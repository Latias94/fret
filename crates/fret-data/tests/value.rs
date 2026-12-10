use std::sync::Arc;

use fret_data::{
    DataStore, MountId, PathId, PathInterner, UiValue, UiValueCodec, ValueKey, ValueKeyError,
    ValueKind,
};

#[test]
fn path_keys_preserve_ids_and_mount_paths_stay_distinct() {
    let mut paths = PathInterner::default();
    assert_eq!(paths.intern("$locale.rev"), PathId::LOCALE_REV);
    let local = paths.intern(&MountId("mod.hud".into()).qualify("tab"));
    assert_ne!(local, paths.intern("tab"));
    assert_eq!(paths.resolve(local), Some("mod.hud.tab"));
    assert_eq!(paths.id("mod.hud.tab"), Some(local));
    assert_eq!(paths.id("unregistered"), None);

    let mut store = DataStore::new();
    let key = store.key::<Arc<str>>("mod.hud.tab");
    assert_eq!(key.id(), local);
    let copy = key;
    assert_eq!(key.id(), copy.id());
    assert_eq!(size_of_val(&key), size_of::<PathId>());
}

#[test]
fn selector_keys_share_numeric_and_string_equality() {
    let text = Arc::<str>::from("row");
    let value = text.clone().encode().unwrap();
    assert_eq!(ValueKey::try_from(&value), Ok(ValueKey::Str(text)));
    assert_eq!(
        ValueKey::try_from(&1.0_f64.encode().unwrap()),
        Ok(ValueKey::I64(1))
    );
    assert_eq!(
        ValueKey::try_from(&1.5_f64.encode().unwrap()),
        Err(ValueKeyError(ValueKind::F64))
    );
    assert_eq!(
        ValueKey::try_from(&UiValue::F64(-0.0)),
        Ok(ValueKey::I64(0))
    );
    assert_eq!(
        ValueKey::try_from(&UiValue::F64(i64::MIN as f64)),
        Ok(ValueKey::I64(i64::MIN))
    );
    for value in [i64::MAX as f64, f64::INFINITY, f64::NAN] {
        assert_eq!(
            ValueKey::try_from(&UiValue::F64(value)),
            Err(ValueKeyError(ValueKind::F64))
        );
    }
}

#[test]
fn codecs_use_canonical_value_variants() {
    assert_eq!(i32::KIND, ValueKind::I64);
    assert_eq!(i32::decode(&7_i32.encode().unwrap()), Some(7));
    assert_eq!(i32::decode(&UiValue::I64(i64::MAX)), None);
    assert_eq!(f32::decode(&UiValue::F64(f64::MAX)), None);
    assert_eq!(bool::decode(&UiValue::Null), None);

    let text = Arc::<str>::from("row");
    let value = text.clone().encode().unwrap();
    assert!(Arc::ptr_eq(&text, &Arc::<str>::decode(&value).unwrap()));
}

#[test]
fn unsigned_codec_preserves_full_unsigned_storage_domain() {
    let mut store = DataStore::new();
    let key = store.try_key::<u64>("count").unwrap();
    assert!(store.set_typed(key, i64::MAX as u64));
    assert!(store.set_typed(key, u64::MAX));
    assert_eq!(store.get_typed(key), Some(u64::MAX));
    assert_eq!(u64::decode(&UiValue::I64(-1)), None);
    assert_eq!(usize::decode(&UiValue::I64(-1)), None);
    if let Ok(value) = usize::try_from(u64::MAX) {
        assert_eq!(value.encode(), Some(UiValue::U64(u64::MAX)));
    }
    assert_eq!(
        String::decode(&UiValue::from("count")),
        Some("count".into())
    );
    assert_eq!(u32::decode(&UiValue::from(u32::MAX)), Some(u32::MAX));
    assert_eq!(f32::decode(&UiValue::from(0.5_f32)), Some(0.5));
}

#[test]
fn locale_and_theme_paths_cannot_be_hidden_as_private_data() {
    use fret_data::PathPrivacy;
    let mut store = DataStore::new();
    let token = store.path("$surface.input");
    assert!(store.set(token, 7_i32.into()));
    assert!(!store.set_privacy(token, PathPrivacy::Secret));
    assert!(!store.set_privacy(PathId::LOCALE_REV, PathPrivacy::Secret));
    assert_eq!(store.get(token).and_then(UiValue::as_i64), Some(7));
}

#[test]
fn unsigned_wire_values_and_keys_round_trip_without_narrowing() {
    let mut store = DataStore::new();
    let key = store.key::<u64>("unsigned");
    for number in [u64::MAX, u64::MAX - 1, i64::MAX as u64 + 1] {
        let value = UiValue::from(number);
        assert_eq!(value.as_u64(), Some(number));
        assert_eq!(value.as_i64(), None);
        assert_eq!(ValueKey::try_from(&value), Ok(ValueKey::U64(number)));
        assert_eq!(
            serde_json::to_string(&value).unwrap(),
            format!(r#"{{"$u64":"{number}"}}"#)
        );
        assert_eq!(
            serde_json::from_str::<UiValue>(&serde_json::to_string(&value).unwrap()).unwrap(),
            value
        );
        assert!(store.set_typed(key, number));
        assert_eq!(store.get_typed(key), Some(number));
    }
    assert_ne!(UiValue::U64(u64::MAX), UiValue::U64(u64::MAX - 1));
    assert_eq!(UiValue::U64(u64::MAX).as_f64(), None);
    for invalid in [
        r#"{"$u64":18446744073709551615}"#,
        r#"{"$u64":"01"}"#,
        r#"{"$u64":"18446744073709551616"}"#,
        r#"{"$u64":"1","extra":0}"#,
    ] {
        assert!(
            serde_json::from_str::<UiValue>(invalid).is_err(),
            "{invalid}"
        );
    }
}

#[test]
fn keyed_rows_reuse_exact_unsigned_identities_after_reload_reorders_them() {
    use fret_core::UiTree;
    use fret_data::runtime::{BundleMountOptions, FretBundle};

    let bundle = FretBundle::compile_single_module(
        r#"@fret(1)
extern readonly rows: List<u64>
export component Main() {
    col &table {
        for row in rows key row { text(f"ID: {row}") }
    }
}
"#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let rows = store.path("rows");
    let values = [u64::MAX, u64::MAX - 1, i64::MAX as u64 + 1].map(UiValue::U64);
    assert!(store.set(rows, values.to_vec().into()));
    let paths = [rows];
    let options = BundleMountOptions {
        extern_paths: &paths,
        ..Default::default()
    };
    let mut mount = bundle
        .mount("Main", &mut tree, &mut store, options)
        .unwrap();
    let table = mount.named_node("table").unwrap();
    let original = tree.children(table).to_vec();
    assert_eq!(original.len(), values.len());
    for (&node, value) in original.iter().zip(&values) {
        assert_eq!(
            tree.text_content(node).unwrap().as_str(),
            format!("ID: {value}")
        );
    }
    assert!(store.set(rows, values.into_iter().rev().collect::<Vec<_>>().into()));
    mount
        .reload(&bundle, "Main", &mut tree, &mut store, options)
        .unwrap();
    assert_eq!(
        tree.children(table),
        original.into_iter().rev().collect::<Vec<_>>()
    );
}

#[test]
fn formatted_text_retains_all_unsigned_digits_through_ingress() {
    use fret_core::UiTree;
    use fret_data::{parse_blueprint, patch::mount_blueprint};

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let count = store.key::<u64>("count");
    assert!(store.set_typed(count, u64::MAX));
    let mut mount = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(
            r#"@fret(1)
extern readonly count: u64
export component Main() { text &label(f"{count}") }
"#,
        )
        .unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let label = mount.named_node("label").unwrap();
    assert_eq!(
        tree.text_content(label).unwrap().as_str(),
        u64::MAX.to_string()
    );
    assert!(store.set_typed(count, u64::MAX - 1));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(
        tree.text_content(label).unwrap().as_str(),
        (u64::MAX - 1).to_string()
    );
}

#[test]
fn eager_loop_position_keeps_its_own_binding_when_the_item_is_discarded() {
    use fret_core::UiTree;
    use fret_data::runtime::FretBundle;

    let bundle = FretBundle::compile_single_module(
        r#"@fret(1)
const labels: List<String> = ["alpha", "beta"]
export component Main() {
    col &table {
        for _, position in labels key position { text(f"{position}") }
    }
}
"#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = bundle
        .mount("Main", &mut tree, &mut store, Default::default())
        .unwrap();
    let table = mount.named_node("table").unwrap();
    let labels: Vec<_> = tree
        .children(table)
        .iter()
        .map(|&node| tree.text_content(node).unwrap().as_str())
        .collect();
    assert_eq!(labels, ["0", "1"]);
}
