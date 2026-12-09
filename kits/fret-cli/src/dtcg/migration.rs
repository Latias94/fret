use super::json::Value;
use super::value::{Kind, color_json, parse_hex};
use super::{Document, Error, inherited_kind, invalid, join};

pub(super) fn upgrade_colors(document: &mut Document, raw: &mut Value) -> Result<(), Error> {
    for (path, token) in &mut document.tokens {
        let Some(kind @ (Kind::Color | Kind::Shadow | Kind::Border | Kind::Gradient)) =
            Kind::declared(&token.properties, path)?.or(inherited_kind(&document.groups, path)?)
        else {
            continue;
        };
        upgrade(kind, &mut token.value, path)?;

        // JSON Pointers check the declared document, including references into composite values.
        if let Some(value) = path
            .split('.')
            .try_fold(&mut *raw, |node, part| node.get_mut(part))
            .and_then(|token| token.get_mut("$value"))
        {
            upgrade(kind, value, path)?;
        }
    }
    Ok(())
}

fn upgrade(kind: Kind, value: &mut Value, path: &str) -> Result<(), Error> {
    match (kind, value) {
        (Kind::Color, value) => upgrade_color(value, path),
        (Kind::Shadow | Kind::Gradient, Value::Array(layers)) => {
            for (index, layer) in layers.iter_mut().enumerate() {
                upgrade_color_field(layer, &format!("{path}[{index}]"))?;
            }
            Ok(())
        }
        (Kind::Shadow | Kind::Border, layer) => upgrade_color_field(layer, path),
        _ => Ok(()),
    }
}

fn upgrade_color_field(layer: &mut Value, path: &str) -> Result<(), Error> {
    if let Some(color) = layer.get_mut("color") {
        upgrade_color(color, &join(path, "color"))?;
    }
    Ok(())
}

fn upgrade_color(value: &mut Value, path: &str) -> Result<(), Error> {
    if let Some(hex) = value.as_str().filter(|text| text.starts_with('#')) {
        let rgba = parse_hex(hex).ok_or_else(|| invalid(path, "expected #rrggbb or #rrggbbaa"))?;
        *value = color_json(rgba);
    }
    Ok(())
}
