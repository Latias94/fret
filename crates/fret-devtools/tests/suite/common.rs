use fret_data::UiValue;

pub(super) fn field<'a>(value: &'a UiValue, key: &str) -> &'a UiValue {
    &value.as_object().unwrap()[key]
}
