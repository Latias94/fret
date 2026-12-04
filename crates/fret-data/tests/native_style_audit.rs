use fret_core::layout::{Direction, LayoutPass, ViewportMetrics};
use fret_core::{PseudoState, UiTree};
use fret_data::asset::{
    AssetBytes, AssetUri, LoadOutcome, MemoryAssetProvider, load_native_blueprint,
};
use fret_data::patch::{CustomTagSpec, mount_blueprint};
use fret_data::schema::{PartSpec, PublicCardinality, PublicPartDescriptor, TagDescriptor};
use fret_data::{DataStore, parse_native_blueprint};
use fret_render::Color;

#[test]
fn attached_styles_share_the_cascade_and_keep_declaring_scope() {
    let blueprint = parse_native_blueprint(
        r#"@fret(1)
@tokens { tone: 0.75; }
style layer components (.card:hover) { opacity: 0.25; }
style layer overrides (.card) { bg: #112233; }
template Card {
    @tokens { tone: 0.375; }
    box &card {
        class: "card";
        style layer components { opacity: $(tone); }
        style layer components (:hover) { opacity: 0.5; }
        text &detail { value: "detail"; }
    }
}
template Wrapped { Card; }
template Main {
    box &instance {
        Wrapped {
            style layer components { opacity: $(tone); bg: #ffffff; }
            style layer components (Wrapped:hover) { opacity: 0.875; }
        }
    }
    box &local_card { Card; }
    box &local { style layer components { opacity: 0.5; } }
    box &unlayered { style { opacity: 0.625; } }
    box &fixed { class: "card"; style { opacity: 0.625; } opacity: 0.125; }
}
"#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mounted = mount_blueprint(&mut tree, &mut store, blueprint, "Main", None).unwrap();
    let root = mounted.root();
    let instance = tree.find_by_key(root, "instance").unwrap();
    let card = tree.find_by_key(instance, "card").unwrap();
    let local_card = tree.find_by_key(root, "local_card").unwrap();
    let local_card = tree.find_by_key(local_card, "card").unwrap();
    let local = tree.find_by_key(root, "local").unwrap();
    let unlayered = tree.find_by_key(root, "unlayered").unwrap();
    let fixed = tree.find_by_key(root, "fixed").unwrap();
    assert_eq!(tree.style(card).unwrap().opacity, 0.75);
    assert_eq!(
        tree.style(card).unwrap().background,
        Color::from_hex("#112233").unwrap()
    );
    assert_eq!(tree.style(local).unwrap().opacity, 0.5);
    assert_eq!(tree.style(local_card).unwrap().opacity, 0.375);
    assert_eq!(tree.style(unlayered).unwrap().opacity, 0.625);
    assert_eq!(tree.style(fixed).unwrap().opacity, 0.125);
    let opacity = mounted
        .cascade_trace(&tree, &store, card)
        .into_iter()
        .find(|trace| trace.property == "opacity")
        .unwrap();
    let winner = &opacity.declarations[opacity.winner.unwrap()];
    assert_eq!(winner.layer.as_deref(), Some("components"));
    assert_eq!(
        store.resolve_path(winner.token_dependencies[0]),
        Some(mounted.namespace().qualify("$tone").as_str())
    );

    tree.set_pseudo_state(card, PseudoState::HOVERED, true);
    tree.set_pseudo_state(local_card, PseudoState::HOVERED, true);
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.style(card).unwrap().opacity, 0.875);
    assert_eq!(tree.style(local_card).unwrap().opacity, 0.5);
    tree.set_pseudo_state(card, PseudoState::HOVERED, false);
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.style(card).unwrap().opacity, 0.75);
    assert_eq!(
        tree.style(tree.find_by_key(root, "detail").unwrap())
            .unwrap()
            .opacity,
        1.0
    );
}

#[test]
fn instance_styles_only_target_the_called_root_or_its_public_endpoint() {
    let source = r#"@fret(1)
template Card { box { text &detail @part(private) @export-part(title = private, cardinality: one) { value: "detail"; } } }
template Main {
    box &styled { Card { style (Card::part(title)) { opacity: 0.25; } } }
    box &unstyled { Card; }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = mount_blueprint(
        &mut tree,
        &mut store,
        parse_native_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    for (key, opacity) in [("styled", 0.25), ("unstyled", 1.0)] {
        let owner = tree.find_by_key(mounted.root(), key).unwrap();
        let detail = tree.find_by_key(owner, "detail").unwrap();
        assert_eq!(tree.style(detail).unwrap().opacity, opacity);
    }
    for target in ["text", "&detail", ".detail"] {
        let source = source.replace("Card::part(title)", target);
        let error = parse_native_blueprint(&source)
            .unwrap()
            .compile(&[])
            .unwrap_err();
        assert!(
            error.message.contains("callee root or a public endpoint"),
            "{error}"
        );
    }

    for body in ["", "box; box;"] {
        let source = format!(
            "@fret(1)\ntemplate Card {{ {body} }}\ntemplate Main {{ Card {{ style {{ opacity: 0.5; }} }} }}"
        );
        let error = parse_native_blueprint(&source)
            .unwrap()
            .compile(&[])
            .unwrap_err();
        assert!(error.message.contains("native root"), "{error}");
    }
}

const ENDPOINT_OWNER: CustomTagSpec = CustomTagSpec::new("endpoint_owner", &[])
    .with_parts(&[PartSpec::required("thumb").with_max_count(1)]);
const FORWARD_OWNER: CustomTagSpec = CustomTagSpec::new("forward_owner", &[]).with_parts(&[]);

fn endpoint_descriptor() -> TagDescriptor {
    let mut descriptor = ENDPOINT_OWNER.descriptor("audit", 1, "audit.endpoint_owner");
    descriptor.public_parts.push(PublicPartDescriptor {
        key: "handle".into(),
        part: "thumb".into(),
        cardinality: PublicCardinality::One,
        style_groups: [
            "hit".into(),
            "layout".into(),
            "motion".into(),
            "paint".into(),
        ]
        .into(),
    });
    descriptor
}

fn forward_descriptor() -> TagDescriptor {
    let mut descriptor = FORWARD_OWNER.descriptor("audit", 1, "audit.forward_owner");
    descriptor.public_parts.push(PublicPartDescriptor {
        key: "primary".into(),
        part: "root".into(),
        cardinality: PublicCardinality::One,
        style_groups: ["motion".into(), "paint".into()].into(),
    });
    descriptor
}

#[test]
fn public_part_style_grants_narrow_at_each_forwarding_hop() {
    let tags = [
        ENDPOINT_OWNER.with_authoring_descriptor(endpoint_descriptor),
        FORWARD_OWNER.with_authoring_descriptor(forward_descriptor),
    ];
    let source = r#"@fret(1)
style (Leaf::part(handle)) { width: 18px; }
style (Wrapper::part(primary), .fallback) { bg: #112233; @transition(bg, 80ms, "ease"); }
keyframes shift { from { translate-x: 0px; } to { translate-x: 2px; } }
template Leaf { endpoint_owner { box @part(thumb) @export-part(handle = thumb, cardinality: one); } }
template Middle { Leaf @export-part(middle = handle, cardinality: one); }
template Wrapper { forward_owner { Middle @export-part(primary = middle, cardinality: one); } }
template Main { Wrapper; }
"#;
    parse_native_blueprint(source)
        .unwrap()
        .compile(&tags)
        .unwrap();
    for rejected in [
        "width: 24px",
        "@animation(track: \"shift\", frames: \"shift\", duration: 80ms, curve: \"ease\")",
    ] {
        let source = source.replace("bg: #112233", rejected);
        let error = parse_native_blueprint(&source)
            .unwrap()
            .compile(&tags)
            .unwrap_err();
        assert!(
            error
                .message
                .contains("does not grant style property group"),
            "{error}"
        );
    }
}

#[test]
fn aliased_recipe_tokens_win_their_resolved_logical_edges_in_both_directions() {
    let mut assets = MemoryAssetProvider::default();
    for (path, source) in [
        (
            "main.fret",
            r#"@fret(1)
import "recipe.fret" as ui
@tokens { space.edge: 11px; space.lead: 13px; }
style layer components (.pill[size="small"]) { padding-left: $(space.edge); }
template Main { box &pill { class: "pill"; size: "small"; width: 64px; height: 32px; } }
"#,
        ),
        (
            "recipe.fret",
            r#"@fret(1)
@tokens { space.edge: 3px; space.lead: 5px; }
layer components {
    export recipe Sizes(size: ["small"]) {
        ("small") { style (.pill) { padding-inline: $(space.edge); padding-start: $(space.lead); } }
    }
}
"#,
        ),
    ] {
        assets
            .insert(path, AssetBytes::Static(source.as_bytes()))
            .unwrap();
    }
    let LoadOutcome::Ready(blueprint) =
        load_native_blueprint(&mut assets, &AssetUri::new("main.fret").unwrap()).unwrap()
    else {
        panic!("expected loaded Native module");
    };
    let imported_file = blueprint
        .declarations("style")
        .find(|style| style.exported)
        .unwrap()
        .span
        .file_id;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mounted = mount_blueprint(&mut tree, &mut store, blueprint, "Main", None).unwrap();
    let node = tree.find_by_key(mounted.root(), "pill").unwrap();
    for (locale, direction, right) in [
        ("en", Direction::Ltr, 3.0),
        ("ar", Direction::Rtl, 5.0),
        ("en", Direction::Ltr, 3.0),
    ] {
        store.set_system_locale(Some(locale), direction);
        mounted.flush(&mut tree, &mut store).unwrap();
        tree.layout(LayoutPass::new(ViewportMetrics::new([240.0, 120.0])));
        let outer = tree.bounds(node).unwrap();
        let content = tree.content_bounds(node).unwrap();
        assert_eq!(content.x - outer.x, 11.0, "{direction:?}");
        assert_eq!(
            outer.x + outer.width - (content.x + content.width),
            right,
            "{direction:?}"
        );
        let traces = mounted.cascade_trace(&tree, &store, node);
        for (property, file, token) in [
            ("padding-left", 0, "$space.edge"),
            ("padding-end", imported_file, "$ui::space.edge"),
            ("padding-start", imported_file, "$ui::space.lead"),
        ] {
            let trace = traces
                .iter()
                .find(|trace| trace.property == property)
                .unwrap();
            let winner = &trace.declarations[trace.winner.unwrap()];
            assert_eq!(winner.source.unwrap().file_id, file, "{property}");
            let expected = mounted.namespace().qualify(token);
            let dependencies: Vec<_> = winner
                .token_dependencies
                .iter()
                .filter_map(|&path| store.resolve_path(path))
                .collect();
            assert!(
                dependencies.contains(&expected.as_str()),
                "{property}: {dependencies:?}"
            );
        }
    }
}
