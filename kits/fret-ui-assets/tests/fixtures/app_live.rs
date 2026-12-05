use std::collections::BTreeMap;

use fret_data::{DataStore, UiValue};

pub fn store() -> DataStore {
    let mut store = DataStore::new();
    let choices = [("draft", "Draft"), ("final", "Final")].map(|(id, label)| {
        UiValue::Object(
            BTreeMap::from([("id".into(), id.into()), ("label".into(), label.into())]).into(),
        )
    });
    let choices = UiValue::List(choices.into());
    for (name, value) in [
        (
            "initial_range",
            UiValue::List([20.0_f64.into(), 80.0_f64.into()].into()),
        ),
        ("initial_exports", UiValue::List([].into())),
        ("choices", choices.clone()),
        ("slides", choices.clone()),
        ("steps", choices.clone()),
        ("menu_items", choices),
    ] {
        let path = store.path(name);
        assert!(store.set(path, value));
    }
    store
}
