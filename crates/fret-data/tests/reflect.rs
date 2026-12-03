use std::borrow::Cow;

use fret_data::{UiReflect, UiSchema, UiValue, reflect::FieldRejection};

struct LegacyField(bool);

impl UiReflect for LegacyField {
    fn schema(&self) -> Cow<'static, UiSchema> {
        Cow::Owned(UiSchema {
            type_name: "LegacyField".into(),
            fields: Vec::new(),
        })
    }

    fn get_field(&self, path: &str) -> Option<UiValue> {
        (path == "visible").then_some(self.0.into())
    }

    fn set_field(&mut self, path: &str, value: UiValue) -> bool {
        if let ("visible", UiValue::Bool(value)) = (path, value) {
            self.0 = value;
            true
        } else {
            false
        }
    }
}

#[test]
fn structured_write_defaults_to_the_legacy_setter() {
    let mut object = LegacyField(false);
    assert_eq!(object.try_set_field("visible", true.into()), Ok(()));
    let FieldRejection { code, message } = object
        .try_set_field("visible", "invalid".into())
        .unwrap_err();
    assert_eq!(code, "field.rejected");
    assert!(message.contains("visible"));
    assert_eq!(object.get_field("visible"), Some(true.into()));
}
