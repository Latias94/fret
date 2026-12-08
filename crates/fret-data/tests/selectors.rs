use std::sync::Arc;

use fret_core::{PseudoState, UiTree};
use fret_data::{
    DataStore, parse_blueprint,
    patch::{Selector, mount_blueprint},
};
use fret_render::Color;
use fret_syntax::SyntaxKind;

#[test]
fn selector_cst_lowers_without_retaining_the_green_node() {
    let parse = fret_syntax::parse(
        "@fret(1)\n// 猫\nstyle (.button:is(.ready, :hover):not(:disabled, [variant=r#\"busy\"#])) {}\n",
    );
    assert!(parse.is_ok(), "{:?}", parse.diagnostics());
    let cst = parse
        .root()
        .descendants()
        .find(|node| node.kind() == SyntaxKind::Selector)
        .unwrap();
    let weak = Arc::downgrade(cst.green());
    let owned = Selector::from_cst(&cst, 41).unwrap();
    assert_eq!(Selector::from_text(cst.text()).unwrap(), owned);
    drop(cst);
    drop(parse);
    assert!(weak.upgrade().is_none());
}

#[test]
fn invalid_fragments_cannot_cross_node_boundaries() {
    for invalid in [
        "*",
        "box > text",
        "box text",
        "Dialog:hover::part(primary)",
        ".leaf:not(:is(.a, .b))",
        ".leaf:is(:not(.a))",
        ".leaf:missing",
        ".leaf[variant=2xs]",
    ] {
        assert!(Selector::from_text(invalid).is_err(), "{invalid}");
    }
    let part = Selector::from_text("app::Dialog::part(primary):hover").unwrap();
    assert_eq!(part.endpoint(), Some(("app::Dialog", "primary")));
}

#[test]
fn predicate_count_does_not_increase_priority() {
    let blueprint = parse_blueprint(
        r#"@fret(1)
style (.target.armed:not(:disabled)) { opacity: 0.2 }
style (.target:is(.armed, .another)) { opacity: 0.8 }
template Main { box { class: "target armed" } }
"#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = mount_blueprint(&mut tree, &mut store, blueprint, "Main", None).unwrap();
    let target = tree.children(mounted.root())[0];
    assert_eq!(tree.style(target).unwrap().opacity, 0.8);
}

#[test]
fn selector_list_uses_the_highest_currently_matching_tier() {
    let red = Color::from_hex("#ff0000").unwrap();
    let blue = Color::from_hex("#0000ff").unwrap();
    let blueprint = parse_blueprint(
        r#"@fret(1)
style (.base.refined) { bg: #0000ff }
style (.base, .base:hover) { bg: #ff0000 }
template Main { box { class: "base refined" } }
"#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mounted = mount_blueprint(&mut tree, &mut store, blueprint, "Main", None).unwrap();
    let target = tree.children(mounted.root())[0];
    assert_eq!(tree.style(target).unwrap().background, blue);
    tree.set_pseudo_state(target, PseudoState::HOVERED, true);
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.style(target).unwrap().background, red);
    tree.set_pseudo_state(target, PseudoState::HOVERED, false);
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.style(target).unwrap().background, blue);
}

#[test]
fn layers_and_typed_predicates_select_by_local_facts() {
    let blueprint = parse_blueprint(
        r#"@fret(1)
@style-facts { size: "small" | "large" }
style layer overrides (.target[size="small"], box.target[size="small"]) { opacity: 0.8 }
style layer base (.target) { opacity: 0.2 }
template Main {
    box @fact(size, "small") { class: "target" }
    box @fact(size, "large") { class: "target" }
}
"#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = mount_blueprint(&mut tree, &mut store, blueprint, "Main", None).unwrap();
    let children = tree.children(mounted.root());
    assert_eq!(tree.style(children[0]).unwrap().opacity, 0.8);
    assert_eq!(tree.style(children[1]).unwrap().opacity, 0.2);
}

#[test]
fn duplicate_local_fact_points_at_the_second_attachment() {
    let source = r#"@fret(1)
@style-facts { tone: String }
template Main { box @fact(tone, "light") @fact(tone, "dark"); }
"#;
    let error = parse_blueprint(source).unwrap_err();
    assert_eq!(error.message, "duplicate style fact contribution");
    assert_eq!(
        error.span.start,
        source.find("@fact(tone, \"dark\")").unwrap()
    );
}

#[test]
fn attribute_equality_preserves_type_and_false_presence() {
    let source = r#"@fret(1)
@style-facts { probe-dirty: Bool }
style (.target) { opacity: 0.2 }
style (.target[probe-dirty]) { opacity: 0.4; background: #ff0000 }
style (.target[probe-dirty=false]) { opacity: 0.6 }
style (.target:not([probe-dirty])) { opacity: 0.9 }
template Main {
    box @fact(probe-dirty, false) { class: "target" }
    box { class: "target" }
}
"#;
    let wrong_type = source.replace("[probe-dirty=false]", r#"[probe-dirty="false"]"#);
    let error = parse_blueprint(&wrong_type)
        .and_then(|blueprint| blueprint.compile(&[]))
        .unwrap_err();
    assert!(error.message.contains("domain of `probe-dirty`"), "{error}");
    let blueprint = parse_blueprint(source).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = mount_blueprint(&mut tree, &mut store, blueprint, "Main", None).unwrap();
    let children = tree.children(mounted.root());
    let present = tree.style(children[0]).unwrap();
    let absent = tree.style(children[1]).unwrap();
    assert_eq!(present.opacity, 0.6);
    assert_eq!(present.background, Color::from_srgb8(255, 0, 0, 255));
    assert_eq!(absent.opacity, 0.9);
    assert_eq!(absent.background, Color::TRANSPARENT);
}

#[test]
fn shared_styles_reject_unindexed_unbound_and_feedback_selectors() {
    for (head, property, expected) in [
        ("(:not(.target))", "opacity", "requires a positive"),
        (
            "(Dialog::part(primary))",
            "opacity",
            "bound public endpoint",
        ),
        (
            "(.target:not([data-visual-hover]))",
            "width",
            "paint or compositing",
        ),
        (
            "(.target:is(:hover, :active))",
            "width",
            "hit geometry or layout",
        ),
    ] {
        let source = format!(
            r#"@fret(1)
style {head} {{ {property}: 0.5 }}
template Main {{ box {{ class: "target" }} }}
"#
        );
        let error = parse_blueprint(&source)
            .and_then(|blueprint| blueprint.compile(&[]))
            .unwrap_err();
        assert!(error.message.contains(expected), "{head}: {error}");
    }
    let source = "@fret(1)\nstyle layer custom (.target) { opacity: 0.5 }";
    let error = parse_blueprint(source).unwrap_err();
    assert_eq!(error.span.start, source.find("custom").unwrap());
}
