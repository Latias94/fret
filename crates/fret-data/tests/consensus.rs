use std::collections::BTreeMap;

use fret_core::UiTree;
use fret_data::{DataStore, UiValue, parse_blueprint};

const SOURCE: &str = r#"@fret(1)
extern reading: Consensus<Number>?
template Main {
    text(match (reading) {
        Same(value) => f"value={value:.1}",
        SameNull => "uniform null",
        Mixed => "mixed",
        Unavailable(reason) => reason,
        null => "absent projection",
    }) { key: "reading" }
}
"#;

fn variant(case: &str, value: UiValue) -> UiValue {
    UiValue::Object(BTreeMap::from([(case.into(), value)]).into())
}

#[test]
fn consensus_extern_accepts_four_cases_and_distinguishes_absence() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let path = store.path("reading");
    let mut mount = parse_blueprint(SOURCE)
        .unwrap()
        .compile(&[])
        .unwrap()
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let text = tree.find_by_key(mount.root(), "reading").unwrap();
    for (value, expected) in [
        (variant("Same", 2.5.into()), "value=2.5"),
        ("SameNull".into(), "uniform null"),
        ("Mixed".into(), "mixed"),
        (
            variant("Unavailable", "target missing".into()),
            "target missing",
        ),
        (UiValue::Null, "absent projection"),
    ] {
        assert!(store.set(path, value));
        mount.flush(&mut tree, &mut store).unwrap();
        assert_eq!(
            mount.active_prop(&store, text, "value"),
            Some(expected.into())
        );
    }
    for invalid in [
        "Unavailable".into(),
        variant("Unavailable", 7.into()),
        variant("Same", UiValue::Null),
        variant("SameNull", UiValue::Null),
        variant("Same", "wrong type".into()),
        "Unknown".into(),
    ] {
        assert!(!store.set(path, invalid));
    }
    assert_eq!(store.get(path), Some(&UiValue::Null));
}

#[test]
fn nullable_payloads_and_incomplete_matches_fail_linking() {
    for source in [
        SOURCE.replace("Consensus<Number>?", "Consensus<Number?>"),
        SOURCE.replace("SameNull => \"uniform null\",", ""),
        "@fret(1)\ntemplate Main { state value: Consensus<Value> = Same(null) }".into(),
    ] {
        assert!(parse_blueprint(&source).unwrap().compile(&[]).is_err());
    }
}
