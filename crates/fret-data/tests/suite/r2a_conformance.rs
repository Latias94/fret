use fret_core::{
    ChangeSource, EventKind, PseudoState, UiTree,
    layout::{AxisSizing, ContainerTopology, Length},
};
use fret_data::{
    ActionWireEnvelope, ActionWirePayload, DataStore, UiValue,
    asset::{AssetBytes, AssetUri, LoadOutcome, MemoryAssetProvider, PackageRoots, load_blueprint},
    parse_blueprint,
    patch::{CustomTagSpec, mount_blueprint, patch_blueprint},
    runtime::{BundleMountOptions, FretBundle},
};

#[test]
fn rejects_invalid_types_signatures_and_unexhaustive_matches() {
    for source in [
        "component Empty() { row }\nexport component Main() { Empty(typo: 9) }",
        "export component Main(value: Missing) { row }",
        "state values: List<Int> = [\"wrong\"]\nexport component Main() { row }",
        "enum A { Next(B) }\nstruct B { parent: A }\nexport component Main() { row }",
        "extern readonly status: Bool\nexport component Main() { match status { true => { row } } }",
        "state count: Int = -9223372036854775809\nexport component Main() { row }",
        "export component Main() { out a: Int = b; out b: Int = a; row }",
    ] {
        let source = format!("@fret(1)\n{source}\n");
        let error = parse_blueprint(&source).unwrap_err();
        assert!(error.message.starts_with("E"), "{source}: {error}");
    }
}

#[test]
fn enum_wire_and_typed_match_keep_exact_integer_payloads() {
    let payload = UiValue::List([UiValue::U64(1), UiValue::U64(u64::MAX)].into());
    let envelope = ActionWireEnvelope {
        action: "report".into(),
        payload: ActionWirePayload::Payload(payload.clone()),
    };
    assert_eq!(
        ActionWireEnvelope::from_json(&envelope.to_json().unwrap()).unwrap(),
        envelope
    );
    let source = r#"@fret(1)
enum ReadingState { Waiting, Reading(u64) }
extern readonly reading: ReadingState
export component Main() {
    row &sample {
        when match reading { .Reading(_) => true, .Waiting => false } { opacity: 0.4 }
        text &reading_label(match reading { .Reading(value) => f"{value}", .Waiting => "waiting" })
    }
}
"#;
    let bundle = FretBundle::compile_single_module(source).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let reading = store.path("reading");
    assert!(store.set(reading, payload));
    let mut mount = bundle
        .mount(
            "Main",
            &mut tree,
            &mut store,
            BundleMountOptions {
                extern_paths: &[reading],
                ..Default::default()
            },
        )
        .unwrap();
    let sample = mount.named_node("sample").unwrap();
    let label = mount.named_node("reading_label").unwrap();
    assert_eq!(tree.style(sample).unwrap().opacity, 0.4);
    assert_eq!(
        tree.text_content(label).unwrap().as_str(),
        u64::MAX.to_string()
    );
    assert!(store.set(reading, UiValue::U64(0)));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.style(sample).unwrap().opacity, 1.0);
    assert_eq!(tree.text_content(label).unwrap().as_str(), "waiting");
}

#[test]
fn layout_primitives_keep_their_topologies_and_flow_direction() {
    let source = r#"@fret(1)
export component Main() {
    row &line(w: 200px) { spacer &space }
    col &column
    grid &table
    stack &layers
    frame &panel
    flow &vertical(dir: .col)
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
    for (name, topology) in [
        ("line", ContainerTopology::Row),
        ("column", ContainerTopology::Col),
        ("table", ContainerTopology::Grid),
        ("layers", ContainerTopology::Stack),
        ("panel", ContainerTopology::Frame),
        ("vertical", ContainerTopology::Flow),
    ] {
        assert_eq!(
            tree.style(mounted.named_node(name).unwrap())
                .unwrap()
                .topology,
            Some(topology)
        );
    }
    assert_eq!(
        tree.style(mounted.named_node("space").unwrap()).unwrap().w,
        Some(AxisSizing::Fr(1.0))
    );
    assert_eq!(
        tree.style(mounted.named_node("space").unwrap()).unwrap().h,
        Some(AxisSizing::Fixed(Length::Px(0.0)))
    );
    assert_eq!(
        tree.style(mounted.named_node("vertical").unwrap())
            .unwrap()
            .flow_axis,
        fret_core::layout::LayoutAxis::Y
    );
}

#[test]
fn linked_outputs_scoped_lets_and_structural_match() {
    let source = r#"@fret(1)
enum Status { Blank, Ready(Int) }
component Form(initial: Int) {
    out status: Status = .Ready(initial)
    row
}
export component Main() {
    Form &form(initial: 9)
    let value: Status = &form.status
    match value {
        .Ready(number) => { let label = f"value {number}"; text &result(label) }
        .Blank => { text("blank") }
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
    let result = mounted.named_node("result").unwrap();
    assert_eq!(tree.text_content(result).unwrap().as_str(), "value 9");
    let reordered = source.replace(
        ".Ready(number) => { let label = f\"value {number}\"; text &result(label) }\n        .Blank => { text(\"blank\") }",
        ".Blank => { text(\"blank\") }\n        .Ready(number) => { let label = f\"value {number}\"; text &result(label) }",
    );
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mounted,
        parse_blueprint(&reordered).unwrap(),
    )
    .unwrap();
    assert_eq!(mounted.named_node("result"), Some(result));
    assert_eq!(tree.text_content(result).unwrap().as_str(), "value 9");
}

#[test]
fn skin_inline_and_dynamic_layers_keep_precedence() {
    let source = r#"@fret(1)
skin Panel {
    opacity: 0.3
    when .hover {
        opacity: 0.4
        when .pressed { opacity: 0.5 }
    }
}
export component Main() {
    row &base(skin: Panel)
    row &styled(skin: Panel, opacity: 0.6) {
        when .hover { opacity: 0.8 }
    }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let base = mount.named_node("base").unwrap();
    let styled = mount.named_node("styled").unwrap();
    assert_eq!(tree.style(base).unwrap().opacity, 0.3);
    assert_eq!(tree.style(styled).unwrap().opacity, 0.6);
    for id in [base, styled] {
        tree.set_pseudo_state(id, PseudoState::HOVERED, true);
        tree.set_pseudo_state(id, PseudoState::ACTIVE, true);
    }
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.style(base).unwrap().opacity, 0.5);
    assert_eq!(tree.style(styled).unwrap().opacity, 0.8);
    tree.set_pseudo_state(base, PseudoState::ACTIVE, false);
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.style(base).unwrap().opacity, 0.4);
}

#[test]
fn qualified_tag_and_component_use_the_same_symbol_resolution_entry() {
    let mut provider = MemoryAssetProvider::new(PackageRoots::new());
    for (path, source) in [
        (
            "main.fret",
            "@fret(1)\nimport \"./controls.fret\" as ui\nexport component Main() { timeline::Scrubber &scrubber; ui::Button &play() }\n",
        ),
        (
            "controls.fret",
            "@fret(1)\nexport component Button() { text(\"Play\") }\n",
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
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    assert_eq!(
        mounted.tag(mounted.named_node("scrubber").unwrap()),
        Some("timeline::Scrubber")
    );
    assert_eq!(
        tree.text_content(mounted.named_node("play").unwrap())
            .unwrap()
            .as_str(),
        "Play"
    );
}

#[test]
fn index_follows_the_current_slice_and_key_survives_reordering() {
    let source = r#"@fret(1)
extern readonly items: List<String>
export component Main() {
    col &list {
        for item, idx in items key item { text(f"{idx}: {item}") }
    }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let items = store.path("items");
    assert!(store.set(
        items,
        vec![UiValue::from("one"), UiValue::from("two")].into()
    ));
    let mut mounted = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let list = mounted.named_node("list").unwrap();
    let [one, two]: [_; 2] = tree.children(list).try_into().unwrap();
    assert_eq!(tree.text_content(one).unwrap().as_str(), "0: one");
    assert_eq!(tree.text_content(two).unwrap().as_str(), "1: two");
    assert!(store.set(
        items,
        vec![UiValue::from("two"), UiValue::from("one")].into()
    ));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.children(list), [two, one]);
    assert_eq!(tree.text_content(two).unwrap().as_str(), "0: two");
    assert_eq!(tree.text_content(one).unwrap().as_str(), "1: one");
}

#[test]
fn handler_let_captures_the_value_before_the_next_staged_write() {
    let source = r#"@fret(1)
action report(Int)
export component Main() {
    state counter: Int = 2
    out count: Int = counter
    button &report {
        on click => {
            set counter = counter + 1
            let snapshot: Int = counter
            set counter = counter + 10
            emit report(snapshot)
        }
        text("Report")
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
    let button = mounted.named_node("report").unwrap();
    assert!(tree.trigger(button, &EventKind::Click, ChangeSource::Programmatic));
    let actions = store
        .publish_frame(&mut tree, [&mut mounted])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    assert!(matches!(
        actions.as_slice(),
        [fret_core::UiAction::Trigger {
            payload: Some(UiValue::I64(3)),
            ..
        }]
    ));
    assert_eq!(mounted.output("count"), Some(&UiValue::I64(13)));
}

#[test]
fn imported_skins_keep_their_own_parameter_types_and_values() {
    let mut provider = MemoryAssetProvider::new(PackageRoots::new());
    for (path, source) in [
        (
            "main.fret",
            "@fret(1)\nimport \"./left.fret\" as left\nimport \"./right.fret\" as right\nexport component Main() { left::Face &first(); right::Face &second(); row &plain }\n",
        ),
        (
            "left.fret",
            "@fret(1)\nskin FaceSkin(tone: Bool) { opacity: tone ? 0.4 : 0.2 }\nexport component Face() { row(skin: FaceSkin(tone: true)) }\n",
        ),
        (
            "right.fret",
            "@fret(1)\nenum Tone { Quiet, Loud }\nskin FaceSkin(tone: Tone) { opacity: tone == .Quiet ? 0.7 : 1.0 }\nexport component Face() { row(skin: FaceSkin(tone: .Quiet)) }\n",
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
    let mount = mount_blueprint(&mut tree, &mut store, blueprint, "Main", None).unwrap();
    for (handle, expected) in [("first", 0.4), ("second", 0.7), ("plain", 1.0)] {
        assert_eq!(
            tree.style(mount.named_node(handle).unwrap())
                .unwrap()
                .opacity,
            expected
        );
    }
}
