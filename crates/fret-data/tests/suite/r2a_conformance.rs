use fret_core::{
    UiTree,
    layout::{Display, FlexDirection},
};
use fret_data::{
    ActionWireEnvelope, ActionWirePayload, DataStore, UiValue, parse_blueprint,
    patch::{mount_blueprint, patch_blueprint},
};

fn reject(body: &str, expected: &str) {
    let source = format!("@fret(1)\n{body}\n");
    let result = parse_blueprint(&source).and_then(|blueprint| blueprint.compile(&[]));
    let error = result.unwrap_err();
    assert!(error.message.contains(expected), "{body}: {error:?}");
}

#[test]
fn rejects_invalid_types_signatures_facts_and_retired_syntax() {
    for (source, expected) in [
        (
            "template Empty {}\ntemplate Main { Empty(typo: 9); }",
            "unknown argument",
        ),
        ("template Main { param value: Missing; }", "unknown type"),
        (
            "style (box[tonez=\"x\"]) { opacity: 0.5; }\ntemplate Main { box; }",
            "unknown selector attribute",
        ),
        (
            "state values: List<Int> = [\"wrong\"]\ntemplate Main {}",
            "does not match",
        ),
        (
            "export enum A { Next(B) }\nexport struct B { parent: List<A>; }\ntemplate Main {}",
            "cyclic",
        ),
        (
            "@style-facts { state-color: Color; }\ntemplate Main { box @fact(state-color, #ff0000) @fact(state-color, #00ff00); }",
            "duplicate style fact",
        ),
        (
            "extern value: Consensus<Int?>\ntemplate Main {}",
            "nullable",
        ),
        (
            "extern status: Bool\ntemplate Main { match (status) { true => { box; } } }",
            "exhaustive",
        ),
        (
            "style layer unlayered (box) { opacity: 0; }",
            "unexpected contextual keyword",
        ),
        ("recipe Test {}", "expected"),
        ("template Main { box @when(true); }", "directive"),
        (
            "state count: Int = -9223372036854775809\ntemplate Main {}",
            "out-of-range number",
        ),
        (
            "template Main { out a: Int = b; out b: Int = a; }",
            "cyclic",
        ),
    ] {
        reject(source, expected);
    }
}

#[test]
fn enum_wire_and_discriminant_selector_keep_exact_integer_payloads() {
    let payload = UiValue::Object(std::sync::Arc::new(
        [("Reading".into(), UiValue::U64(u64::MAX))]
            .into_iter()
            .collect(),
    ));
    let envelope = ActionWireEnvelope {
        action: "report".into(),
        payload: ActionWirePayload::Payload(payload.clone()),
    };
    assert_eq!(
        ActionWireEnvelope::from_json(&envelope.to_json().unwrap()).unwrap(),
        envelope
    );
    let source = r#"@fret(1)
export enum ReadingState { Waiting, Reading(u64) }
extern readonly reading: ReadingState
@style-facts { reading-state: ReadingState; }
style (box[reading-state=Reading]) { opacity: 0.4; }
style (box[reading-state=Waiting]) { opacity: 0.7; }
template Main { box @fact(reading-state, reading) { key: "sample"; } }
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let reading = store.path("reading");
    assert!(store.set(reading, payload));
    let mut mounted = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let sample = tree.find_by_key(mounted.root(), "sample").unwrap();
    assert_eq!(tree.style(sample).unwrap().opacity, 0.4);
    assert_eq!(mounted.active_prop(&store, sample, "reading-state"), None);
    assert_eq!(
        mounted.active_prop(&store, sample, "@fact:reading-state"),
        None
    );
    assert!(store.set(reading, UiValue::from("Waiting")));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.style(sample).unwrap().opacity, 0.7);
}

#[test]
fn retained_layout_aliases_defaults_and_overrides() {
    let source = r#"@fret(1)
template Main {
    row { key: "row"; }
    col { key: "col"; }
    grid { key: "grid"; }
    spacer { key: "spacer"; }
    row { key: "override"; flex-direction: "column"; }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let find = |key| tree.find_by_key(mounted.root(), key).unwrap();
    for key in ["row", "col", "grid", "spacer", "override"] {
        assert_eq!(mounted.tag(find(key)), Some("box"));
    }
    assert_eq!(
        tree.style(find("row")).unwrap().flex_direction,
        FlexDirection::Row
    );
    assert_eq!(
        tree.style(find("col")).unwrap().flex_direction,
        FlexDirection::Column
    );
    assert_eq!(tree.style(find("grid")).unwrap().display, Display::Grid);
    assert_eq!(tree.style(find("spacer")).unwrap().flex_grow, 1.0);
    assert_eq!(
        tree.style(find("override")).unwrap().flex_direction,
        FlexDirection::Column
    );
}

#[test]
fn linked_outputs_scoped_lets_and_structural_match() {
    let source = r#"@fret(1)
export enum Status { Blank, Ready(Int) }
template Form {
    param initial: Int;
    out status: Status = Ready(initial);
    box;
}
template Main {
    Form &form(initial: 9);
    let value: Status = &form.status;
    match (value) {
        Ready(number) => { let label = f"value {number}"; text(label) { key: "result"; } }
        Blank => { text("blank"); }
    }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mounted = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let result = tree.find_by_key(mounted.root(), "result").unwrap();
    assert_eq!(
        mounted.active_prop(&store, result, "value"),
        Some("value 9".into())
    );
    let reordered = source
        .replace(
            "        Ready(number)",
            "        Blank => { text(\"blank\"); }\n        Ready(number)",
        )
        .replace("\n        Blank => { text(\"blank\"); }\n    }", "\n    }");
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mounted,
        parse_blueprint(&reordered).unwrap(),
    )
    .unwrap();
    assert_eq!(tree.find_by_key(mounted.root(), "result"), Some(result));
}

#[test]
fn nested_rules_keep_source_order_and_four_layer_precedence() {
    let source = r#"@fret(1)
style layer reset (box) { opacity: 0.1; }
style layer base (box) { opacity: 0.2; }
style (box) {
    opacity: 0.3;
    .ready { opacity: 0.4; .armed { opacity: 0.5; } }
    .ready { opacity: 0.6; }
}
style layer overrides (box.armed) { opacity: 0.9; }
template Main {
    box { key: "base"; }
    box { key: "nested"; class: "ready"; }
    box { key: "override"; class: "ready armed"; }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    for (key, expected) in [("base", 0.3), ("nested", 0.6), ("override", 0.9)] {
        let node = tree.find_by_key(mounted.root(), key).unwrap();
        assert_eq!(tree.style(node).unwrap().opacity, expected);
    }
}

#[test]
fn qualified_tag_and_template_use_the_same_symbol_resolution_entry() {
    use fret_data::asset::{
        AssetBytes, AssetUri, LoadOutcome, MemoryAssetProvider, PackageRoots, load_blueprint,
    };
    use fret_data::patch::{CustomTagSpec, MountOptions};
    let mut provider = MemoryAssetProvider::new(PackageRoots::new());
    for (path, source) in [
        (
            "main.fret",
            "@fret(1)\nimport \"style.fret\" as style\ntemplate Main { timeline::Scrubber { key: \"scrubber\"; }; style::Button; }\n",
        ),
        (
            "style.fret",
            "@fret(1)\nexport template Button { button(\"Play\") { key: \"play\"; } }\n",
        ),
    ] {
        provider
            .insert(path, AssetBytes::Static(source.as_bytes()))
            .unwrap();
    }
    let LoadOutcome::Ready(blueprint) =
        load_blueprint(&mut provider, &AssetUri::new("main.fret").unwrap()).unwrap()
    else {
        panic!("resident fixture")
    };
    let module = blueprint
        .compile(&[CustomTagSpec::new("Scrubber", &[]).with_projected_contract("timeline", 1)])
        .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = module
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let find = |key| tree.find_by_key(mounted.root(), key).unwrap();
    assert_eq!(mounted.tag(find("scrubber")), Some("timeline::Scrubber"));
    assert_eq!(mounted.tag(find("play")), Some("button"));
}

#[test]
fn index_follows_the_current_slice_and_key_survives_reordering() {
    let blueprint = parse_blueprint(
        r#"@fret(1)
extern readonly items: List<String>
template Main {
    slot content {
        for item, idx in (items) key (item.self) { text(f"{idx}: {item}") { key: item; } }
    }
}
"#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let items = store.path("items");
    assert!(store.set(
        items,
        vec![UiValue::from("one"), UiValue::from("two")].into()
    ));
    let mut mounted = mount_blueprint(&mut tree, &mut store, blueprint, "Main", None).unwrap();
    let one = tree.find_by_key(mounted.root(), "one").unwrap();
    let two = tree.find_by_key(mounted.root(), "two").unwrap();
    assert_eq!(
        mounted.active_prop(&store, one, "value"),
        Some("0: one".into())
    );
    assert_eq!(
        mounted.active_prop(&store, two, "value"),
        Some("1: two".into())
    );
    assert!(store.set(
        items,
        vec![UiValue::from("two"), UiValue::from("one")].into()
    ));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.find_by_key(mounted.root(), "one"), Some(one));
    assert_eq!(tree.find_by_key(mounted.root(), "two"), Some(two));
    assert_eq!(
        mounted.active_prop(&store, two, "value"),
        Some("0: two".into())
    );
}

#[test]
fn handler_let_captures_the_value_before_the_next_staged_write() {
    use fret_core::{ActiveInputDevice, InputEvent, SeatId};
    let blueprint = parse_blueprint(
        r#"@fret(1)
action report(Int)
template Main {
    state counter: Int = 2;
    button("Report") {
        key: "report";
        on click => {
            set counter = counter + 1;
            let snapshot: Int = counter;
            set counter = counter + 10;
            emit report(snapshot);
        }
    }
}
"#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = mount_blueprint(&mut tree, &mut store, blueprint, "Main", None).unwrap();
    let button = tree.find_by_key(mounted.root(), "report").unwrap();
    let seat = SeatId(3);
    assert!(tree.set_focus_for_seat(mounted.root(), seat, button));
    let _ = tree.dispatch(
        mounted.root(),
        InputEvent::Confirm {
            seat,
            device: ActiveInputDevice::Gamepad,
        },
        Default::default(),
    );
    let actions = store
        .publish_frame(&mut tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    assert_eq!(actions.len(), 1);
    assert!(matches!(
        actions[0],
        fret_core::UiAction::Trigger {
            payload: Some(UiValue::I64(3)),
            ..
        }
    ));
    assert_eq!(
        mounted.get_local(&store, mounted.instance(button).unwrap(), "counter"),
        Some(&UiValue::I64(13))
    );
}

#[test]
fn imported_skins_share_fact_spelling_without_sharing_values() {
    use fret_data::asset::{
        AssetBytes, AssetUri, LoadOutcome, MemoryAssetProvider, PackageRoots, load_blueprint,
    };
    let mut provider = MemoryAssetProvider::new(PackageRoots::new());
    for (path, source) in [
        (
            "main.fret",
            "@fret(1)\nimport \"left.fret\" as left\nimport \"right.fret\" as right\ntemplate Main { left::Face; right::Face; box { key: \"plain\"; class: \"face\"; } }\n",
        ),
        (
            "left.fret",
            "@fret(1)\n@style-facts { tone: Bool; }\nexport style (.face[tone=true]) { opacity: 0.4; }\nexport template Face { box @fact(tone, true) { key: \"left\"; class: \"face\"; } }\n",
        ),
        (
            "right.fret",
            "@fret(1)\n@style-facts { tone: String; }\nexport style (.face[tone=\"quiet\"]) { opacity: 0.7; }\nexport template Face { box @fact(tone, \"quiet\") { key: \"right\"; class: \"face\"; } }\n",
        ),
    ] {
        provider
            .insert(path, AssetBytes::Static(source.as_bytes()))
            .unwrap();
    }
    let LoadOutcome::Ready(blueprint) =
        load_blueprint(&mut provider, &AssetUri::new("main.fret").unwrap()).unwrap()
    else {
        panic!("resident fixture")
    };
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = mount_blueprint(&mut tree, &mut store, blueprint, "Main", None).unwrap();
    for (key, expected) in [("left", 0.4), ("right", 0.7), ("plain", 1.0)] {
        let node = tree.find_by_key(mounted.root(), key).unwrap();
        assert_eq!(tree.style(node).unwrap().opacity, expected);
    }
}

#[test]
fn rule_token_override_preserves_its_lexical_scope() {
    use fret_data::asset::{
        AssetBytes, AssetUri, LoadOutcome, MemoryAssetProvider, PackageRoots, load_blueprint,
    };
    let mut provider = MemoryAssetProvider::new(PackageRoots::new());
    for (path, source) in [
        (
            "main.fret",
            "@fret(1)\nimport \"tokens.fret\" as app\nstyle (.target) { @tokens { override app::alpha: 0.25; } opacity: $(app::alpha); }\ntemplate Main { box { key: \"target\"; class: \"target\"; }; box { key: \"other\"; opacity: $(app::alpha); } }\n",
        ),
        (
            "tokens.fret",
            "@fret(1)\n@tokens { export alpha: Number = 0.75; }\n",
        ),
    ] {
        provider
            .insert(path, AssetBytes::Static(source.as_bytes()))
            .unwrap();
    }
    let LoadOutcome::Ready(blueprint) =
        load_blueprint(&mut provider, &AssetUri::new("main.fret").unwrap()).unwrap()
    else {
        panic!("resident fixture")
    };
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = mount_blueprint(&mut tree, &mut store, blueprint, "Main", None).unwrap();
    for (key, expected) in [("target", 0.25), ("other", 0.75)] {
        let node = tree.find_by_key(mounted.root(), key).unwrap();
        assert_eq!(tree.style(node).unwrap().opacity, expected);
    }
}

#[test]
fn handle_anchor_and_public_key_are_independent() {
    let source = r#"@fret(1)
style (&handle) { opacity: 0.5; }
template Main {
    box &handle @anchor("source-site") { key: "public"; }
    box &other { key: "handle"; }
    box &private;
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let root = mounted.root();
    assert_eq!(
        tree.style(tree.find_by_key(root, "public").unwrap())
            .unwrap()
            .opacity,
        0.5
    );
    assert_eq!(
        tree.style(tree.find_by_key(root, "handle").unwrap())
            .unwrap()
            .opacity,
        1.0
    );
    assert!(tree.find_by_key(root, "source-site").is_none());
    assert!(tree.find_by_key(root, "private").is_none());
}
