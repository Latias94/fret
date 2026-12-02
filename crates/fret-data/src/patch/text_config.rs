use fret_core::text::{ImePurpose, TextEditConfig};

use super::style::{prop_name, text_input_multiline};
use crate::UiValue;
use crate::blueprint::{BlueprintNode, Parsed, PropExpr, fail, invalid};
use crate::schema::TEXT_INPUT_PROPS;

pub(super) fn is_option(name: &str) -> bool {
    TEXT_INPUT_PROPS
        .iter()
        .any(|property| property.name == name)
}

pub(super) fn read(node: &BlueprintNode) -> Parsed<Option<TextEditConfig>> {
    let Some(multiline) = text_input_multiline(&node.tag) else {
        return Ok(None);
    };
    let mut config = TextEditConfig::default().with(|config| config.multiline = multiline);
    for entry in &*node.entries {
        let (name, bound) = prop_name(&node.tag, entry.field());
        if !is_option(name) {
            continue;
        }
        let (false, PropExpr::Literal(value)) = (bound, &entry.value) else {
            return fail(entry.span, format!("`{name}` requires a literal value"));
        };
        apply(&mut config, name, value)
            .map_err(|expected| invalid(entry.span, format!("`{name}` requires {expected}")))?;
    }
    Ok(Some(config))
}

pub(super) fn valid(name: &str, value: &UiValue) -> Option<bool> {
    is_option(name).then(|| apply(&mut TextEditConfig::default(), name, value).is_ok())
}

fn apply(config: &mut TextEditConfig, name: &str, value: &UiValue) -> Result<(), &'static str> {
    let flag = match name {
        "multiline" => &mut config.multiline,
        "primary-enter-submit" => &mut config.submit_on_primary_enter,
        "clear-on-escape" => &mut config.clear_on_escape,
        "select-all-on-focus" => &mut config.select_all_on_focus,
        "deselect-on-focus-loss" => &mut config.deselect_on_focus_loss,
        "middle-mouse-paste" => &mut config.middle_mouse_paste,
        "max-length" => {
            config.max_length = optional_integer(value).ok_or("a non-negative integer or null")?;
            return Ok(());
        }
        "caret-blink-ms" => {
            config.caret_blink_interval_ms =
                optional_integer(value).ok_or("a u32 millisecond count or null")?;
            return Ok(());
        }
        "ime-purpose" => {
            config.ime_purpose = match value.as_str() {
                Some("normal") => ImePurpose::Normal,
                Some("password") => ImePurpose::Password,
                Some("number") => ImePurpose::Number,
                Some("decimal") => ImePurpose::Decimal,
                Some("email") => ImePurpose::Email,
                Some("url") => ImePurpose::Url,
                Some("phone") => ImePurpose::Phone,
                Some("search") => ImePurpose::Search,
                _ => return Err("a named IME purpose"),
            };
            return Ok(());
        }
        _ => return Err("a named editor option"),
    };
    *flag = value.as_bool().ok_or("a literal boolean")?;
    Ok(())
}

fn optional_integer<T: TryFrom<i64>>(value: &UiValue) -> Option<Option<T>> {
    if *value == UiValue::Null {
        return Some(None);
    }
    Some(Some(T::try_from(value.as_i64()?).ok()?))
}
