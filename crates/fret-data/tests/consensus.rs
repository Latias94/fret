use fret_core::UiTree;
use fret_data::{DataStore, UiValue, parse_blueprint, patch::mount_blueprint};

const SOURCE: &str = r#"@fret(1)
enum Consensus<T> { Same(T), SameNull, Mixed, Unavailable(String) }
extern readonly reading: Consensus<Number>?
export component Main() {
    text &reading_label(match reading {
        .Same(value) => f"value={value:.1}",
        .SameNull => "uniform null",
        .Mixed => "mixed",
        .Unavailable(reason) => reason,
        null => "absent projection",
    })
}
"#;

fn variant(case: u64, payload: UiValue) -> UiValue {
    UiValue::List([UiValue::U64(case), payload].into())
}

#[test]
fn consensus_extern_accepts_four_cases_and_distinguishes_absence() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let path = store.path("reading");
    let mut mount = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(SOURCE).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let text = mount.named_node("reading_label").unwrap();
    assert_eq!(
        tree.text_content(text).unwrap().as_str(),
        "absent projection"
    );
    for (value, expected) in [
        (variant(0, 2.5.into()), "value=2.5"),
        (UiValue::U64(1), "uniform null"),
        (UiValue::U64(2), "mixed"),
        (variant(3, "target missing".into()), "target missing"),
        (UiValue::Null, "absent projection"),
    ] {
        assert!(store.set(path, value));
        mount.flush(&mut tree, &mut store).unwrap();
        assert_eq!(mount.named_node("reading_label"), Some(text));
        assert_eq!(tree.text_content(text).unwrap().as_str(), expected);
    }
}

#[test]
fn consensus_payloads_and_incomplete_matches_fail_linking() {
    for (source, code) in [
        (SOURCE.replace(".SameNull => \"uniform null\",", ""), "E213"),
        (SOURCE.replace("f\"value={value:.1}\"", "value"), "E205"),
        ("@fret(1)\nenum Consensus<T> { Same(T), SameNull, Mixed, Unavailable(String) }\nexport component Main() { state reading: Consensus<Number> = .Same(null); row }".into(), "E205"),
    ] {
        let error = parse_blueprint(&source).unwrap_err();
        assert!(error.message.starts_with(code), "{error}");
    }
}
