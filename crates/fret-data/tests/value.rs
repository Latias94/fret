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
fn unsigned_codec_rejects_values_outside_the_signed_storage_domain() {
    let mut store = DataStore::new();
    let key = store.try_key::<u64>("count").unwrap();
    assert!(store.set_typed(key, i64::MAX as u64));
    assert!(!store.set_typed(key, i64::MAX as u64 + 1));
    assert_eq!(store.get_typed(key), Some(i64::MAX as u64));
    assert_eq!(u64::decode(&UiValue::I64(-1)), None);
    assert_eq!(usize::decode(&UiValue::I64(-1)), None);
    if let Ok(value) = usize::try_from(u64::MAX) {
        assert_eq!(value.encode(), None);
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
