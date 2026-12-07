use fret_core::{ChangeSource, EventKind, UiTree};
use fret_data::patch::{CustomTagSpec, mount_blueprint, mount_blueprint_with_tags};
use fret_data::schema::{FieldDescriptor, TagDescriptor, TypeDescriptor};
use fret_data::{DataStore, UiAction, UiValue, parse_blueprint};

fn emission_source(ty: &str, payload: &str) -> String {
    format!(
        "@fret(1)\naction save({ty})\ntemplate Main {{ button &run {{ key: \"run\"; on click => emit save({payload}); }} }}"
    )
}

#[test]
fn static_action_payload_checks_elements_and_nullable_map_entries() {
    for (ty, payload) in [
        ("List<u64>", r#"["bad"]"#),
        ("List<u64>", "[-1]"),
        ("List<u64>", "[1]"),
        ("List<u64>", "[null]"),
        (
            "Map<List<u64>?>",
            r#"{missing: null, present: [1u64, "bad"]}"#,
        ),
        ("Map<List<u64>?>", "{present: [-1]}"),
        ("Map<List<u64>?>", "{present: 3u64}"),
        (r#"List<"open" | "closed">"#, r#"["pending"]"#),
    ] {
        let error = parse_blueprint(&emission_source(ty, payload))
            .unwrap()
            .compile(&[])
            .unwrap_err();
        assert!(
            error
                .message
                .contains("action payload does not match its signature"),
            "{ty}, {payload}: {error:?}"
        );
    }
}

#[test]
fn valid_nested_action_payload_preserves_exact_unsigned_values() {
    let source = emission_source(
        "Map<List<u64>?>",
        "{missing: null, empty: [], present: [0u64, 18446744073709551615u64]}",
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(&source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let button = tree.find_by_key(mounted.root(), "run").unwrap();
    assert!(tree.trigger(button, &EventKind::Click, ChangeSource::Programmatic));
    let actions = store
        .publish_frame(&mut tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    let [
        UiAction::Trigger {
            action,
            payload: Some(UiValue::Object(fields)),
            ..
        },
    ] = actions.as_slice()
    else {
        panic!("{actions:?}");
    };
    assert_eq!(store.action_interner().resolve(*action), Some("save"));
    assert_eq!(fields["missing"], UiValue::Null);
    assert_eq!(fields["empty"], UiValue::List([].into()));
    assert_eq!(
        fields["present"],
        UiValue::List([UiValue::U64(0), UiValue::U64(u64::MAX)].into())
    );
}

fn record_descriptor() -> TagDescriptor {
    let mut descriptor = CustomTagSpec::new("audit_tag", &[]).descriptor("audit", 1, "audit.tag");
    descriptor.types.push(TypeDescriptor {
        id: "AuditRecord".into(),
        codec: "filter-text".into(),
        fields: vec![
            FieldDescriptor {
                key: "id".into(),
                kind: "u64".into(),
                nullable: false,
                required: true,
                writable: false,
            },
            FieldDescriptor {
                key: "label".into(),
                kind: "String".into(),
                nullable: true,
                required: false,
                writable: false,
            },
        ],
    });
    descriptor
}

#[test]
fn nested_records_use_the_registered_field_contract() {
    let tags = [CustomTagSpec::new("audit_tag", &[]).with_authoring_descriptor(record_descriptor)];
    for payload in [
        "[{label: null}]",
        "[{id: -1}]",
        "[{id: 1u64, label: 1}]",
        "[{id: 1u64, unexpected: true}]",
    ] {
        let error = parse_blueprint(&emission_source("List<AuditRecord>", payload))
            .unwrap()
            .compile(&tags)
            .unwrap_err();
        assert!(
            error.message.contains("action payload does not match"),
            "{error:?}"
        );
    }
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = mount_blueprint_with_tags(
        &mut tree,
        &mut store,
        parse_blueprint(&emission_source(
            "List<AuditRecord>",
            "[{id: 1u64}, {id: 2u64, label: null}]",
        ))
        .unwrap(),
        "Main",
        None,
        &tags,
    )
    .unwrap();
    let button = tree.find_by_key(mounted.root(), "run").unwrap();
    assert!(tree.trigger(button, &EventKind::Click, ChangeSource::Programmatic));
    assert_eq!(store.publish_frame(&mut tree, []).unwrap().actions.len(), 1);
}

const COMPOSED: &str = r#"@fret(1)
extern incoming: List<u64>
state edited: Bool = false
action first()
action observed(Bool)
action save(List<u64>)
template Wrapper {
    slot body;
}
template Main {
    Wrapper {
        slot body {
            button &run { key: "run"; on click => { set edited = true; emit first(); emit observed(edited); emit save([incoming[0]]); } }
        }
    }
}
"#;

#[test]
fn later_operation_failure_rolls_back_projected_handler_and_action_ids() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let incoming = store.path("incoming");
    assert!(store.set(incoming, UiValue::List([].into())));
    let mounted = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(COMPOSED).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let edited = store
        .find_path(&mounted.namespace().qualify("edited"))
        .unwrap();
    let button = tree.find_by_key(mounted.root(), "run").unwrap();
    let checkpoint = store.action_interner().checkpoint();
    assert!(tree.trigger(button, &EventKind::Click, ChangeSource::Programmatic));
    assert!(
        store
            .publish_frame(&mut tree, [])
            .unwrap()
            .actions
            .is_empty()
    );
    assert_eq!(store.get(edited), Some(&UiValue::Bool(false)));
    assert_eq!(store.action_interner().checkpoint(), checkpoint);

    let valid = UiValue::List([UiValue::U64(u64::MAX)].into());
    assert!(store.set(incoming, valid.clone()));
    assert!(tree.trigger(button, &EventKind::Click, ChangeSource::Programmatic));
    let actions = store
        .publish_frame(&mut tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    let triggers = actions
        .iter()
        .map(|action| match action {
            UiAction::Trigger {
                action, payload, ..
            } => (
                store.action_interner().resolve(*action).unwrap(),
                payload.clone(),
            ),
            action => panic!("unexpected action {action:?}"),
        })
        .collect::<Vec<_>>();
    assert_eq!(
        triggers,
        [
            ("first", None),
            ("observed", Some(UiValue::Bool(true))),
            ("save", Some(valid))
        ]
    );
    assert_eq!(store.get(edited), Some(&UiValue::Bool(true)));
}

#[test]
fn projected_node_cannot_have_duplicate_event_writers() {
    let source = COMPOSED.replace(
        "emit observed(edited); emit save([incoming[0]]); }",
        "} on click => set edited = false;",
    );
    let error = parse_blueprint(&source)
        .and_then(|blueprint| blueprint.compile(&[]))
        .unwrap_err();
    assert!(
        error.message.contains("duplicate event writer"),
        "{error:?}"
    );
}

#[test]
fn dynamic_lists_do_not_implicitly_narrow_to_typed_action_payloads() {
    let source = r#"@fret(1)
extern incoming: List<Value>
action save(List<Int>)
template Main {
    button { on click => emit save(incoming) }
}
"#;
    let error = parse_blueprint(source).unwrap().compile(&[]).unwrap_err();
    assert!(error.message.contains("expression type does not match"));
}
