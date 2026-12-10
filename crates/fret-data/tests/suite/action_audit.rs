use fret_core::UiTree;
use fret_data::{DataStore, UiValue, parse_blueprint};

const RECORD: &str = "struct AuditRecord { id: u64, label: String? = null }";
const NESTED: &str =
    "struct Nested { missing: List<u64>?, empty: List<u64>?, present: List<u64>? }";

fn emission_source(declarations: &str, ty: &str, payload: &str) -> String {
    format!(
        r#"@fret(1)
{declarations}
action save({ty}) = "audit.save"
export component Main() {{
    out draft: {ty} = {payload}
    row &run {{ on press => emit save({payload}) }}
}}
"#
    )
}

fn mount_payload(declarations: &str, ty: &str, payload: &str) -> UiValue {
    let source = parse_blueprint(&emission_source(declarations, ty, payload)).unwrap();
    let module = source.compile(&[]).unwrap();
    let desc = module.action_descriptor("audit.save").unwrap();
    assert_ne!(desc.payload_layout_hash, 0);
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = module
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let action = mount.host_action("audit.save").unwrap();
    assert_eq!(store.action_interner().resolve(action), Some("audit.save"));
    assert!(mount.named_node("run").is_some());
    mount.output("draft").unwrap().clone()
}

#[test]
fn static_action_payload_checks_elements_and_nullable_record_entries() {
    for (declarations, ty, payload) in [
        ("", "List<u64>", r#"["bad"]"#),
        ("", "List<u64>", "[-1]"),
        ("", "List<u64>", "[null]"),
        (
            NESTED,
            "Nested",
            r#"{missing: null, empty: [], present: [1u64, "bad"]}"#,
        ),
        (
            NESTED,
            "Nested",
            "{missing: null, empty: [], present: [-1]}",
        ),
        (
            NESTED,
            "Nested",
            "{missing: null, empty: [], present: 3u64}",
        ),
        ("enum Status { Open, Closed }", "List<Status>", "[.Pending]"),
    ] {
        let source = format!(
            "@fret(1)\n{declarations}\naction save({ty})\nexport component Main() {{ row {{ on press => emit save({payload}) }} }}"
        );
        let error = parse_blueprint(&source).unwrap_err();
        assert!(error.message.contains("E20"), "{ty}, {payload}: {error:?}");
    }
}

#[test]
fn nested_payload_layout_preserves_exact_unsigned_values_and_nullable_lists() {
    let value = mount_payload(
        NESTED,
        "Nested",
        "{missing: null, empty: [], present: [0u64, 18446744073709551615u64]}",
    );
    assert_eq!(
        value,
        UiValue::List(
            [
                UiValue::Null,
                UiValue::List([].into()),
                UiValue::List([UiValue::U64(0), UiValue::U64(u64::MAX)].into()),
            ]
            .into()
        )
    );
}

#[test]
fn nominal_action_payloads_require_declared_fields_and_accept_defaults() {
    for payload in [
        "[{label: null}]",
        "[{id: -1}]",
        "[{id: 1u64, label: 1}]",
        "[{id: 1u64, unexpected: true}]",
    ] {
        let error =
            parse_blueprint(&emission_source(RECORD, "List<AuditRecord>", payload)).unwrap_err();
        assert!(error.message.contains("E20"), "{payload}: {error:?}");
    }
    let value = mount_payload(
        RECORD,
        "List<AuditRecord>",
        "[{id: 1u64}, {id: 2u64, label: null}]",
    );
    assert_eq!(
        value,
        UiValue::List(
            [
                UiValue::List([UiValue::U64(1), UiValue::Null].into()),
                UiValue::List([UiValue::U64(2), UiValue::Null].into()),
            ]
            .into()
        )
    );
}

#[test]
fn projected_handler_payload_is_checked_in_the_callers_scope() {
    let source = r#"@fret(1)
extern readonly incoming: List<u64>
action save(List<u64>)
component Wrapper() { col { slot body } }
export component Main() {
    Wrapper() {
        fill body {
            row { on press => emit save([incoming[0]]) }
        }
    }
}
"#;
    parse_blueprint(source).unwrap();
    let error =
        parse_blueprint(&source.replace("incoming: List<u64>", "incoming: List<Int>")).unwrap_err();
    assert!(error.message.contains("E20"), "{error}");
}

#[test]
fn duplicate_named_payload_arguments_in_a_projected_handler_are_rejected() {
    let source = r#"@fret(1)
action save(count: Int)
component Wrapper() { col { slot body } }
export component Main() {
    Wrapper() {
        fill body {
            row { on press => emit save(count: 1, count: 2) }
        }
    }
}
"#;
    let error = parse_blueprint(source).unwrap_err();
    assert!(error.message.contains("E207"), "{error}");
}

#[test]
fn lists_do_not_implicitly_narrow_to_typed_action_payloads() {
    let source = r#"@fret(1)
extern readonly incoming: List<Number>
action save(List<Int>)
export component Main() { row { on press => emit save(incoming) } }
"#;
    let error = parse_blueprint(source).unwrap_err();
    assert!(error.message.contains("E20"), "{error}");
}
