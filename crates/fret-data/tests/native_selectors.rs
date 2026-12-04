use std::sync::Arc;

use fret_core::{PseudoState, UiTree};
use fret_data::{
    BlueprintEntry, BlueprintNode, DataStore, PropExpr, SourceSpan, UiBlueprint, UiValue,
    parse_blueprint,
    patch::{Selector, mount_blueprint},
};
use fret_render::Color;
use fret_syntax::SyntaxKind;

fn entry(name: Option<&str>, value: impl Into<UiValue>) -> BlueprintEntry {
    BlueprintEntry {
        name: name.map(Into::into),
        value: PropExpr::Literal(value.into()),
        annotation: None,
        span: SourceSpan::default(),
    }
}

fn style(
    selectors: &[&str],
    layer: Option<&str>,
    property: &str,
    value: impl Into<UiValue>,
) -> BlueprintNode {
    let mut entries: Vec<_> = selectors
        .iter()
        .map(|selector| entry(None, *selector))
        .collect();
    entries.extend(layer.map(|layer| entry(Some("layer"), layer)));
    BlueprintNode {
        tag: "style".into(),
        entries: entries.into(),
        children: vec![BlueprintNode {
            tag: property.into(),
            entries: Arc::from([entry(None, value)]),
            children: Vec::new(),
            span: SourceSpan::default(),
            exported: false,
            has_block: false,
        }],
        span: SourceSpan::default(),
        exported: false,
        has_block: true,
    }
}

fn native_blueprint(body: &str, styles: impl IntoIterator<Item = BlueprintNode>) -> UiBlueprint {
    let mut blueprint = parse_blueprint(body).unwrap();
    blueprint.declarations.extend(styles);
    blueprint
}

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
    let owned = Selector::from_native_cst(&cst, 41).unwrap();
    assert_eq!(Selector::from_native_text(cst.text()).unwrap(), owned);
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
        assert!(Selector::from_native_text(invalid).is_err(), "{invalid}");
    }
    let part = Selector::from_native_text("app::Dialog::part(primary):hover").unwrap();
    assert_eq!(part.native_endpoint(), Some(("app::Dialog", "primary")));
}

#[test]
fn predicate_count_does_not_increase_priority() {
    let blueprint = native_blueprint(
        "@fret(1)\ntemplate Main { box { class: \"target armed\" } }",
        [
            style(
                &[".target.armed:not(:disabled)"],
                None,
                "opacity",
                UiValue::F64(0.2),
            ),
            style(
                &[".target:is(.armed, .another)"],
                None,
                "opacity",
                UiValue::F64(0.8),
            ),
        ],
    );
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
    let blueprint = native_blueprint(
        "@fret(1)\ntemplate Main { box { class: \"base refined\" } }",
        [
            style(&[".base.refined"], None, "bg", UiValue::Color(blue)),
            style(&[".base", ".base:hover"], None, "bg", UiValue::Color(red)),
        ],
    );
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
fn native_attribute_equality_preserves_type_and_false_presence() {
    let blueprint = native_blueprint(
        "@fret(1)\ntemplate Main { box { class: \"target\"; dirty: false }; box { class: \"target\" } }",
        [
            style(&[".target"], None, "opacity", 0.2),
            style(&[".target[dirty]"], None, "opacity", 0.4),
            style(&[".target[dirty=false]"], None, "opacity", 0.6),
            style(&[".target[dirty=\"false\"]"], None, "opacity", 0.8),
            style(&[".target:not([dirty])"], None, "opacity", 0.9),
        ],
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = mount_blueprint(&mut tree, &mut store, blueprint, "Main", None).unwrap();
    let children = tree.children(mounted.root());
    assert_eq!(tree.style(children[0]).unwrap().opacity, 0.6);
    assert_eq!(tree.style(children[1]).unwrap().opacity, 0.9);
}

#[test]
fn shared_styles_reject_unindexed_unbound_and_feedback_selectors() {
    for (selector, layer, property, expected) in [
        (":not(.target)", None, "opacity", "requires a positive"),
        (
            "Dialog::part(primary)",
            None,
            "opacity",
            "bound public endpoint",
        ),
        (
            ".target:not([data-visual-hover])",
            None,
            "width",
            "paint or compositing",
        ),
        (
            ".target:is(:hover, :active)",
            None,
            "width",
            "hit geometry or layout",
        ),
        (
            ".target",
            Some("custom"),
            "opacity",
            "unknown Native style layer",
        ),
    ] {
        let blueprint = native_blueprint(
            "@fret(1)\ntemplate Main { box { class: \"target\" } }",
            [style(&[selector], layer, property, UiValue::F64(0.5))],
        );
        let error = blueprint.compile(&[]).unwrap_err();
        assert!(error.message.contains(expected), "{selector}: {error}");
    }
}
