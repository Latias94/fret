#![deny(warnings)]

use fret_bindgen::{
    BindingPayload, BindingPayloadField, Options, generate, generate_with_provider,
};
use fret_core::{ChangeSource, EventKind, UiTree, layout::Length};
use fret_data::{
    ActionWireEnvelope, ActionWireError, ActionWirePayload, DataStore, MountId, UiBlueprint,
    UiValue, ValueKey,
    asset::{AssetBytes, AssetUri, LoadOutcome, MemoryAssetProvider, PackageRoots, load_blueprint},
    parse_blueprint,
    patch::{CompiledModule, VirtualCell, VirtualRegion, mount_blueprint},
};

use generated::{
    Action, Bindings, Boxed, Item, Items, Notice, Outcome, Outer, Size, ValueCase, ValueRecord,
    Wrapper,
};

mod generated {
    #![deny(warnings)]
    include!("fixtures/contracts.rs");
}

mod support;

const SOURCE: &str = include_str!("fixtures/contracts.fret");

fn contracts_blueprint() -> UiBlueprint {
    let mut roots = PackageRoots::new();
    roots.insert("@example/app").unwrap();
    roots.insert("@example/widgets").unwrap();
    let mut provider = MemoryAssetProvider::new(roots);
    let root = "@example/app/contracts.fret";
    for (uri, source) in [
        (root, SOURCE),
        (
            "@example/app/contracts-local.fret",
            include_str!("fixtures/contracts-local.fret"),
        ),
        (
            "@example/widgets/contracts-external.fret",
            include_str!("fixtures/contracts-external.fret"),
        ),
    ] {
        provider
            .insert(uri, AssetBytes::Static(source.as_bytes()))
            .unwrap();
    }
    let LoadOutcome::Ready(blueprint) =
        load_blueprint(&mut provider, &AssetUri::new(root).unwrap()).unwrap()
    else {
        panic!("all sources are in memory");
    };
    blueprint
}

#[test]
fn generic_bindings_compile_and_keep_authored_attributes() {
    let generated = generate(&contracts_blueprint(), &Options::default()).unwrap();
    support::assert_fixture("contracts.rs", &generated);
    for fragment in [
        "/// A typed item.\n/// Its value and optional size are supplied by the host.",
        "/// The host updates this collection.",
        "/// The selected item, with its size.",
        "/// The possible results.",
        "/// The exact host field is named `gen`.",
        "/// A collection with an optional preferred size on each item.",
        "/// Reset the results.",
        "/// The preferred fallback size.",
        "/// Returns its argument.",
        "/// Presentation context.",
        "/// The default theme.",
        "/// Displays typed results.",
        "/// The imported model's fields use its package's enum.",
        "/// The preferred size shared by this package.",
        "#[deprecated]\n",
        "#[deprecated(note = \"Use \\\"Ready\\\".\\nSee the guide.\")]",
    ] {
        assert!(generated.code.contains(fragment), "missing {fragment}");
    }
    let template = &generated.manifest.templates["Main"];
    assert_eq!(template.parameters[0].name, "entries");
    assert_eq!(template.parameters[0].source_type, "Items<Int>");
    assert!(generated.manifest.types.contains_key("ContainerSize"));
    assert!(generated.manifest.types.contains_key("ImportedModel"));
    assert!(generated.manifest.types.contains_key("SecondaryModel"));
    assert!(generated.manifest.types.contains_key("UnusedModel"));
    assert!(generated.manifest.types.contains_key("Unused"));
    assert!(!generated.manifest.types.contains_key("LocalMode"));
}

#[test]
#[allow(deprecated)]
fn selective_aliases_share_one_rust_nominal_type() {
    let compiled = contracts_blueprint().compile(&[]).unwrap();
    let json = r#"{"action":"imported","payload":{"value":{"mode":"Compact","value":"auto"}}}"#;
    let envelope = ActionWireEnvelope::from_json_with_schema(json, &compiled).unwrap();
    let Action::Imported(model) = Action::from_envelope(&envelope).unwrap() else {
        panic!("expected an imported model");
    };
    let model: generated::ImportedModel<generated::ContainerSize> = model;
    let model: generated::SecondaryModel<Size> = model;
    assert_eq!(model.value, Size::from(Length::Auto));
    assert_eq!(model.mode.clone().into_ui_value(), Some("Compact".into()));
    assert_eq!(Action::Imported(model).into_envelope().unwrap(), envelope);
}

#[test]
fn manifest_records_exact_payload_shapes_and_types() {
    let blueprint = contracts_blueprint();
    let manifest = generate(&blueprint, &Options::default()).unwrap().manifest;
    let field = |name: &str, source_type: &str, rust_type: &str| BindingPayloadField {
        name: name.into(),
        source_type: source_type.into(),
        rust_type: rust_type.into(),
    };
    assert_eq!(manifest.actions["reset"], BindingPayload::Unit);
    assert_eq!(
        manifest.actions["select"],
        BindingPayload::Tuple {
            source_type: "Outcome<Item<Int,Size>>".into(),
            rust_type: "Outcome<Item<::core::primitive::i64, Size>>".into(),
        }
    );
    assert_eq!(
        manifest.actions["resize_panel"],
        BindingPayload::NamedFields(vec![
            field("gen", "u64", "::core::primitive::u64"),
            field("width", "Size", "Size"),
            field(
                "caption",
                "String?",
                "::core::option::Option<::std::sync::Arc<::core::primitive::str>>",
            ),
        ])
    );
    let variants = &manifest.enum_payloads["Outcome"];
    assert_eq!(variants["Idle"], BindingPayload::Unit);
    assert_eq!(
        variants["Ready"],
        BindingPayload::Tuple {
            source_type: "T".into(),
            rust_type: "T".into(),
        }
    );
    assert_eq!(
        variants["Update"],
        BindingPayload::NamedFields(vec![field("gen", "T", "T"), field("width", "Size", "Size"),])
    );
    assert_eq!(
        manifest.enum_payloads["Notice"]["Self"],
        BindingPayload::Unit
    );
    assert_eq!(
        generate(&contracts_blueprint(), &Options::default())
            .unwrap()
            .manifest,
        manifest
    );
}

#[test]
#[allow(deprecated)]
fn all_payload_shapes_round_trip_through_the_runtime_wire() {
    let compiled = contracts_blueprint().compile(&[]).unwrap();
    let preferred: generated::OptionalSize = Some(Length::Auto.into());
    let nullable: generated::Maybe<Size> = preferred;
    let item = Item {
        value: 12,
        gen_: None,
    };
    for (action, json) in [
        (Action::Reset, r#"{"action":"reset","payload":"absent"}"#),
        (
            Action::Choose(nullable),
            r#"{"action":"choose","payload":{"value":"auto"}}"#,
        ),
        (
            Action::Select(Outcome::Idle),
            r#"{"action":"select","payload":{"value":"Idle"}}"#,
        ),
        (
            Action::Select(Outcome::Ready(item.clone())),
            r#"{"action":"select","payload":{"value":{"Ready":{"value":12}}}}"#,
        ),
        (
            Action::Select(Outcome::Update {
                gen_: item,
                width: Length::Auto.into(),
            }),
            r#"{"action":"select","payload":{"value":{"Update":{"fields":{"gen":{"value":12},"width":"auto"}}}}}"#,
        ),
        (
            Action::ResizePanel {
                gen_: u64::MAX,
                width: Length::Auto.into(),
                caption: None,
            },
            r#"{"action":"resize_panel","payload":{"fields":{"caption":null,"gen":{"$u64":"18446744073709551615"},"width":"auto"}}}"#,
        ),
    ] {
        assert_action_wire_round_trip(&compiled, action, json);
    }
    for notice in [
        Notice::Self_,
        Notice::Text("hello".into()),
        Notice::Move {
            gen_: 1,
            width: Length::Percent(30.0).into(),
        },
    ] {
        let value = notice.clone().into_ui_value().unwrap();
        assert_eq!(Notice::from_ui_value(&value), Some(notice));
    }
}

fn assert_action_wire_round_trip(compiled: &CompiledModule, action: Action, json: &str) {
    let envelope = ActionWireEnvelope::from_json_with_schema(json, compiled).unwrap();
    let decoded = Action::from_envelope(&envelope).unwrap();
    assert_eq!(decoded, action);
    let encoded = decoded.into_envelope().unwrap();
    assert_eq!(encoded, envelope);
    assert_eq!(encoded.to_json_with_schema(compiled).unwrap(), json);
}

#[test]
fn virtual_cell_instances_use_the_runtime_record_and_region() {
    let compiled = contracts_blueprint().compile(&[]).unwrap();
    let cell = VirtualCell {
        row_key: ValueKey::Str("row".into()),
        col_key: ValueKey::U64(7),
        row_index: 2,
        col_index: 3,
        region: VirtualRegion::Corner,
        value: 13,
    };
    assert_action_wire_round_trip(
        &compiled,
        Action::CellString(Wrapper {
            value: VirtualCell {
                row_key: cell.row_key.clone(),
                col_key: cell.col_key.clone(),
                row_index: cell.row_index,
                col_index: cell.col_index,
                region: cell.region,
                value: "label".into(),
            },
        }),
        r#"{"action":"cell_string","payload":{"value":{"value":{"col_index":3,"col_key":{"$u64":"7"},"region":"Corner","row_index":2,"row_key":"row","value":"label"}}}}"#,
    );
    assert_action_wire_round_trip(
        &compiled,
        Action::CellInt(Wrapper { value: cell }),
        r#"{"action":"cell_int","payload":{"value":{"value":{"col_index":3,"col_key":{"$u64":"7"},"region":"Corner","row_index":2,"row_key":"row","value":13}}}}"#,
    );
    assert_action_wire_round_trip(
        &compiled,
        Action::CellRegion(VirtualRegion::Body),
        r#"{"action":"cell_region","payload":{"value":"Body"}}"#,
    );
}

#[test]
fn nested_and_direct_nullable_instances_share_one_rust_type() {
    let compiled = contracts_blueprint().compile(&[]).unwrap();
    let mut outer: Outer<Option<i64>> = Outer {
        inner: Boxed { value: None },
    };
    let direct: Boxed<Option<i64>> = outer.inner;
    outer.inner = direct.clone();
    assert_action_wire_round_trip(
        &compiled,
        Action::Outer(outer),
        r#"{"action":"outer","payload":{"value":{"inner":{"value":null}}}}"#,
    );
    assert_action_wire_round_trip(
        &compiled,
        Action::Boxed(direct),
        r#"{"action":"boxed","payload":{"value":{"value":null}}}"#,
    );
}

#[test]
fn sizes_preserve_standard_lengths_and_calc_text_on_the_wire() {
    let compiled = contracts_blueprint().compile(&[]).unwrap();
    for (width, json) in [
        (
            Length::Auto.into(),
            r#"{"action":"resize","payload":{"fields":{"width":"auto"}}}"#,
        ),
        (
            Length::Px(12.0).into(),
            r#"{"action":"resize","payload":{"fields":{"width":"12px"}}}"#,
        ),
        (
            Size::Calc("calc(100% - 2px)".into()),
            r#"{"action":"resize","payload":{"fields":{"width":"calc(100% - 2px)"}}}"#,
        ),
    ] {
        assert_action_wire_round_trip(&compiled, Action::Resize { width }, json);
    }
    assert!(matches!(
        Action::Resize {
            width: Size::Calc("calc(invalid)".into())
        }
        .into_envelope(),
        Err(ActionWireError::InvalidValue)
    ));
}

#[test]
fn doc_comments_attach_to_the_next_declaration_across_lf_and_crlf() {
    let source = r##"@fret(1)
/*
/// internal */
export type AfterBlock = Int
export const example: String = r#"raw text
/// internal raw text"#
export type AfterRawString = Int
/// Detached by a blank line.

export type AfterBlankLine = Int
/// Detached by an ordinary comment.
// Ordinary comment.
export type AfterComment = Int
/// A doc comment can mention /* and */.
/// The second line is also attached.
export type Documented = Int @deprecated(note: "use \\\"new\\\"")
"##;
    let generate_code = |source: &str| {
        generate(&parse_blueprint(source).unwrap(), &Options::default())
            .unwrap()
            .code
    };
    let code = generate_code(source);
    assert_eq!(code, generate_code(&source.replace('\n', "\r\n")));
    assert!(!code.contains("/// internal"));
    assert!(!code.contains("/// Detached"));
    assert!(code.contains(concat!(
        "/// A doc comment can mention /* and */.\n",
        "/// The second line is also attached.\n",
        r#"#[deprecated(note = "use \\\"new\\\"")]"#,
    )));
}

#[test]
fn single_fields_named_value_keep_their_payload_wrapper() {
    let blueprint = contracts_blueprint();
    let compiled = blueprint.clone().compile(&[]).unwrap();
    let manifest = generate(&blueprint, &Options::default()).unwrap().manifest;
    let named = BindingPayload::NamedFields(vec![BindingPayloadField {
        name: "value".into(),
        source_type: "Int".into(),
        rust_type: "::core::primitive::i64".into(),
    }]);
    let positional = BindingPayload::Tuple {
        source_type: "ValueRecord".into(),
        rust_type: "ValueRecord".into(),
    };
    assert_eq!(manifest.actions["named"], named);
    assert_eq!(manifest.actions["positional"], positional);
    assert_eq!(manifest.enum_payloads["ValueCase"]["Named"], named);
    assert_eq!(
        manifest.enum_payloads["ValueCase"]["Positional"],
        positional
    );
    for (action, json) in [
        (
            Action::Named { value: 7 },
            r#"{"action":"named","payload":{"fields":{"value":7}}}"#,
        ),
        (
            Action::Positional(ValueRecord { value: 7 }),
            r#"{"action":"positional","payload":{"value":{"value":7}}}"#,
        ),
        (
            Action::ValueCase(ValueCase::Named { value: 7 }),
            r#"{"action":"value_case","payload":{"value":{"Named":{"fields":{"value":7}}}}}"#,
        ),
        (
            Action::ValueCase(ValueCase::Positional(ValueRecord { value: 7 })),
            r#"{"action":"value_case","payload":{"value":{"Positional":{"value":7}}}}"#,
        ),
    ] {
        assert_action_wire_round_trip(&compiled, action, json);
    }
    for swapped in [
        r#"{"action":"named","payload":{"value":{"value":7}}}"#,
        r#"{"action":"positional","payload":{"fields":{"value":7}}}"#,
        r#"{"action":"value_case","payload":{"value":{"Named":{"value":7}}}}"#,
        r#"{"action":"value_case","payload":{"value":{"Positional":{"fields":{"value":7}}}}}"#,
    ] {
        assert!(ActionWireEnvelope::from_json_with_schema(swapped, &compiled).is_err());
        let envelope = ActionWireEnvelope::from_json(swapped).unwrap();
        assert!(matches!(
            Action::from_envelope(&envelope),
            Err(ActionWireError::InvalidValue)
        ));
    }
}

#[test]
fn typed_json_dispatch_enforces_the_js_integer_range_when_requested() {
    let module = contracts_blueprint().compile(&[]).unwrap();
    for json in [
        r#"{"action":"named","payload":{"fields":{"value":9007199254740992}}}"#,
        r#"{"action":"positional","payload":{"value":{"value":9007199254740992}}}"#,
    ] {
        assert!(Action::from_json(json, &module).is_ok());
        assert!(matches!(
            Action::from_js_safe_json(json, &module),
            Err(ActionWireError::UnsafeJsInteger),
        ));
    }
}

#[test]
#[allow(deprecated)]
fn typed_decoders_reject_incorrect_envelope_and_record_shapes() {
    let envelope = Action::ResizePanel {
        gen_: 1,
        width: Length::Auto.into(),
        caption: None,
    }
    .into_envelope()
    .unwrap();
    let ActionWirePayload::Fields(fields) = envelope.payload else {
        panic!("resize requires named fields");
    };
    let positional = ActionWirePayload::Payload(UiValue::Object(fields.clone()));
    for payload in [ActionWirePayload::NoPayload, positional] {
        let envelope = ActionWireEnvelope {
            action: envelope.action.clone(),
            payload,
        };
        assert!(matches!(
            Action::from_envelope(&envelope),
            Err(ActionWireError::InvalidValue)
        ));
    }
    let mut fields = fields.as_ref().clone();
    fields.remove("caption");
    fields.insert("extra".into(), UiValue::Null);
    let wrong_names = ActionWireEnvelope {
        action: envelope.action,
        payload: ActionWirePayload::Fields(fields.into()),
    };
    assert!(matches!(
        Action::from_envelope(&wrong_names),
        Err(ActionWireError::InvalidValue)
    ));

    let fields = UiValue::Object(
        [
            ("gen".into(), UiValue::I64(1)),
            ("width".into(), UiValue::Length(Length::Auto)),
        ]
        .into_iter()
        .collect::<fret_data::value::UiObject>()
        .into(),
    );
    let unwrapped = UiValue::Object(
        [("Move".into(), fields)]
            .into_iter()
            .collect::<fret_data::value::UiObject>()
            .into(),
    );
    assert_eq!(Notice::from_ui_value(&unwrapped), None);
}

#[test]
#[allow(deprecated)]
fn typed_paths_and_named_actions_follow_the_live_contract() {
    let namespace = MountId("contracts".into());
    let mut store = DataStore::new();
    let bindings = Bindings::intern(&mut store, &namespace);
    let items: Items<i64> = vec![
        Item {
            value: 1,
            gen_: None,
        },
        Item {
            value: 2,
            gen_: Some(None),
        },
        Item {
            value: 3,
            gen_: Some(Some(Length::Px(24.0).into())),
        },
    ];
    let preferred: generated::LegacySize = Length::Auto.into();
    assert!(bindings.paths.host_items.set(&mut store, items.clone()));
    assert!(bindings.paths.host_preferred.set(&mut store, preferred));
    assert_eq!(bindings.paths.host_items.get(&store), Some(items));
    assert_eq!(
        bindings.paths.host_preferred.get(&store),
        Some(Size::from(Length::Auto))
    );
    let stored = store
        .get(bindings.paths.host_items.id())
        .unwrap()
        .as_list()
        .unwrap();
    assert_eq!(stored[0].as_object().unwrap().get("gen"), None);
    assert_eq!(
        stored[1].as_object().unwrap().get("gen"),
        Some(&UiValue::Null)
    );
    assert_eq!(
        stored[2].as_object().unwrap().get("gen"),
        Some(&UiValue::Length(Length::Px(24.0)))
    );

    let mut tree = UiTree::new();
    let mount = mount_blueprint(
        &mut tree,
        &mut store,
        contracts_blueprint(),
        generated::Templates::MAIN,
        Some(namespace),
    )
    .unwrap();
    let button = tree.find_by_key(mount.root(), "resize").unwrap();
    assert!(tree.trigger(button, &EventKind::Click, ChangeSource::Programmatic));
    let events = store.drain_actions(&mut tree);
    assert_eq!(events.len(), 1);
    let expected = Action::ResizePanel {
        gen_: u64::MAX,
        width: Length::Auto.into(),
        caption: None,
    };
    assert_eq!(bindings.decode_action(&events[0]), Some(expected.clone()));
    assert_eq!(
        bindings.action_envelope(&store, &events[0]).unwrap(),
        Some(expected.into_envelope().unwrap())
    );
}

#[test]
fn package_bindings_use_the_root_file_spellings() {
    let mut roots = PackageRoots::new();
    roots.insert("@example/widgets").unwrap();
    roots.insert("@example/app").unwrap();
    let mut provider = MemoryAssetProvider::new(roots);
    for (uri, source) in [
        (
            "@example/widgets/surface.fret",
            r#"@fret(1)
export template Panel { LocalView; }
export(package) template LocalView { box; }
export struct Options<T> { value: T }
export(package) struct LocalOptions { value: Int }
export theme public_theme {}
export(package) theme local_theme {}
template Hidden { box; }
"#,
        ),
        (
            "@example/widgets/main.fret",
            r#"@fret(1)
import { LocalOptions as Details, LocalView as Inner, local_theme as night } from "surface.fret"
action update(Details)
template Main { Inner; }
"#,
        ),
        (
            "@example/app/main.fret",
            r#"@fret(1)
import { Panel as Card, Options as CardOptions, public_theme as day } from "@example/widgets/surface.fret"
action update(CardOptions<Int>)
template Main { Card; }
"#,
        ),
    ] {
        provider
            .insert(uri, AssetBytes::Static(source.as_bytes()))
            .unwrap();
    }
    for (uri, template, theme, ty) in [
        ("@example/widgets/main.fret", "Inner", "night", "Details"),
        ("@example/app/main.fret", "Card", "day", "CardOptions"),
    ] {
        let generated = generate_with_provider(
            &mut provider,
            &AssetUri::new(uri).unwrap(),
            &Options {
                entry: Some(template.into()),
                ..Options::default()
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            generated.manifest.templates.keys().collect::<Vec<_>>(),
            &[template]
        );
        assert_eq!(generated.manifest.types.keys().collect::<Vec<_>>(), &[ty]);
        assert!(generated.code.contains(&format!("&str = {theme:?};")));
        for hidden in [
            "LocalView",
            "LocalOptions",
            "local_theme",
            "Hidden",
            "Panel",
        ] {
            assert!(!generated.code.contains(hidden), "{uri} leaked {hidden}");
        }
    }
}
