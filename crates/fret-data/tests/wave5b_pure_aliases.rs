use fret_core::UiTree;
use fret_data::{DataStore, parse_blueprint};

fn mounted_opacity(source: &str) -> ([f32; 2], usize) {
    let module = parse_blueprint(source).unwrap().compile(&[]).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = module
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let first = tree.find_by_key(mount.root(), "first").unwrap();
    let second = tree.find_by_key(mount.root(), "second").unwrap();
    (
        [
            tree.style(first).unwrap().opacity,
            tree.style(second).unwrap().opacity,
        ],
        store.inspect_paths(usize::MAX).count(),
    )
}

#[test]
fn aliases_produce_the_same_cascade_without_store_slots() {
    let aliases = r#"@fret(1)
let dimmed = base / 2.0
let base: Number = 0.8
style (.tile) {
    let alpha = dimmed
    opacity: alpha
    .selected {
        let alpha = alpha + 0.2
        opacity: alpha
    }
}
template Main {
    col {
        box { key: "first"; class: "tile" }
        box { key: "second"; class: "tile selected" }
    }
}
"#;
    let direct = r#"@fret(1)
style (.tile) {
    opacity: 0.8 / 2.0
    .selected { opacity: (0.8 / 2.0) + 0.2 }
}
template Main {
    col {
        box { key: "first"; class: "tile" }
        box { key: "second"; class: "tile selected" }
    }
}
"#;
    let actual = mounted_opacity(aliases);
    assert_eq!(actual.0, [0.4, 0.6]);
    assert_eq!(actual, mounted_opacity(direct));
}

#[test]
fn style_aliases_share_token_dependencies_with_the_inlined_expression() {
    let prefix = "@fret(1)\n@tokens { tone: 0.3 }\n";
    let suffix = "\ntemplate Main { col { box { key: \"first\"; class: \"tile\" }; box { key: \"second\"; class: \"tile\" } } }\n";
    let source = |style| format!("{prefix}{style}{suffix}");
    let actual = mounted_opacity(&source(
        "style (.tile) { let alpha = $(tone); opacity: alpha + 0.2 }",
    ));
    assert_eq!(actual.0, [0.5, 0.5]);
    assert_eq!(
        actual,
        mounted_opacity(&source("style (.tile) { opacity: $(tone) + 0.2 }"))
    );
}

#[test]
fn pattern_bindings_do_not_capture_style_alias_initializers() {
    let source = r#"@fret(1)
let amount = 0.3
style (.tile) {
    let opacity_value = amount
    @tokens { resting: opacity_value }
    opacity: match (0.2) { amount => opacity_value + amount }
    .selected { opacity: $(resting) }
}
template Main {
    col {
        box { key: "first"; class: "tile" }
        box { key: "second"; class: "tile selected" }
    }
}
"#;
    assert_eq!(mounted_opacity(source).0, [0.5, 0.3]);
}

#[test]
fn module_and_style_aliases_reject_cycles_writes_and_effects() {
    for (body, expected) in [
        ("let first = second\nlet second = first", "cyclic"),
        (
            "style (.tile) { let alpha = alpha; opacity: alpha }",
            "invalid pure style let",
        ),
        ("let alpha = &panel.value", "pure"),
        (
            "style (.tile) { let alpha = &panel.value; opacity: alpha }",
            "style let",
        ),
        (
            "let alpha = 0.5\ntemplate Main { button { value: \"Set\"; on click => set alpha = 0.6 } }",
            "read-only",
        ),
    ] {
        let error = parse_blueprint(&format!("@fret(1)\n{body}\n"))
            .and_then(|source| source.compile(&[]))
            .unwrap_err();
        assert!(error.message.contains(expected), "{body}: {error}");
    }
}
