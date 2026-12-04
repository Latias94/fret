use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write,
};

use fret_data::{
    BlueprintEntry, BlueprintNode, PropExpr, UiBlueprint, UiValue, parse_blueprint,
    schema::{PropSchema, PropType},
};
use serde_json::{Number, Value, json};

use super::reference::{Reference, ResolvedToken};
use super::value::{self, Kind, Projection};
use super::{Document, Error, Object, Token, invalid, validate_path};

const GROUPS: &str = "dtcg-groups";
const TYPE: &str = "dtcg-type";
const META: &str = "dtcg-meta";
const ORIGINAL: &str = "dtcg-original";
const PREVIEW: &str = "dtcg-preview";
const REF_PROPERTY: &str = "dtcg-ref-property";
const JSON: &str = "dtcg-json";
const TEXT: &str = "string";
const ESCAPED_NAME: &str = "_dtcg_";

pub(super) fn write(
    document: &Document,
    resolved: &BTreeMap<&str, ResolvedToken<'_>>,
    theme: Option<&str>,
) -> Result<String, Error> {
    let mut output = String::new();
    let mut indent = "";
    if let Some(theme) = theme {
        if theme.trim().is_empty() {
            return Err(invalid("", "expected a nonempty theme name"));
        }
        output.push_str("theme ");
        quote(&mut output, theme);
        output.push_str(" {\n");
        indent = "  ";
    }
    output.push_str(indent);
    output.push_str("tokens");
    if !document.groups.is_empty() {
        property(&mut output, GROUPS, &encoded_json(&document.groups)?);
    }
    output.push_str(" {\n");
    for (path, token) in &document.tokens {
        output.push_str(indent);
        output.push_str("  ");
        write_token(&mut output, path, token, &resolved[path.as_str()])?;
        output.push('\n');
    }
    output.push_str(indent);
    output.push_str("}\n");
    if theme.is_some() {
        output.push_str("}\n");
    }
    parse_blueprint(&output)?;
    Ok(output)
}

fn write_token(
    output: &mut String,
    path: &str,
    token: &Token,
    resolved: &ResolvedToken<'_>,
) -> Result<(), Error> {
    let name = encode_path(path);
    if name.starts_with(|ch: char| ch.is_ascii_digit())
        || matches!(
            name.as_str(),
            "tokens"
                | "export"
                | "param"
                | "state"
                | "style"
                | "import"
                | "true"
                | "false"
                | "null"
                | "inf"
                | "nan"
        )
        || PropSchema::lookup("", &name).kind == PropType::Asset
    {
        // A leading `$` also keeps node names that look like KDL literals unambiguous.
        output.push('$');
    }
    output.push_str(&name);
    output.push(' ');
    let kind = resolved.kind;
    let reference = Reference::read(&token.value, path)?;
    let mut keep_preview = false;
    let keep_original = if let Some(target) = resolved.alias {
        output.push('$');
        output.push_str(&encode_path(target));
        matches!(reference, Some(Reference::Pointer(_)))
    } else {
        let projection = value::project(kind, &resolved.value, path)?;
        let uses_json = projection == Projection::Json;
        match projection {
            Projection::Number(number) => output.push_str(&number.to_string()),
            Projection::Text(text)
                if matches!(kind, Kind::String | Kind::FontFamily) && needs_encoding(&text) =>
            {
                write!(output, "({TEXT})").ok();
                quote(output, &text);
            }
            Projection::Text(text) => quote(output, &text),
            Projection::Json => {
                write!(output, "({JSON})").ok();
                quote(output, &encoded_json(&token.value)?);
            }
        }
        keep_preview = !uses_json
            && (reference.is_some()
                || kind == Kind::Color && value::rgba(&token.value, path).is_err());
        !uses_json
            && (keep_preview
                || kind == Kind::Color
                || matches!(kind, Kind::FontFamily | Kind::FontWeight) && !token.value.is_number())
    };
    let mut metadata = token.properties.clone();
    if let Some(kind) = metadata
        .remove("$type")
        .and_then(|kind| kind.as_str().map(str::to_owned))
    {
        property(output, TYPE, &kind);
    }
    if !metadata.is_empty() {
        property(output, META, &encoded_json(&metadata)?);
    }
    if keep_original {
        property(output, ORIGINAL, &encoded_json(&token.value)?);
    }
    if keep_preview {
        property(output, PREVIEW, &encoded_json(resolved.value.as_ref())?);
    }
    if token.pointer_property {
        write!(output, " {REF_PROPERTY}=#true").ok();
    }
    Ok(())
}

pub(super) fn read(
    blueprint: &UiBlueprint,
    source: Option<&str>,
    theme: Option<&str>,
) -> Result<Document, Error> {
    let mut base = Layer::default();
    let mut has_tokens = false;
    for node in &blueprint.declarations {
        match node.tag.as_str() {
            "tokens" => {
                base.block(blueprint, node)?;
                has_tokens = true;
            }
            "import" if source.is_some() => return Err(unresolved_import(node)),
            _ => {}
        }
    }
    let mut overlay = Layer::default();
    if let Some(theme) = theme {
        let mut found = false;
        for layer in blueprint.declarations("theme").filter(|layer| {
            layer
                .arg(0)
                .and_then(BlueprintEntry::as_str)
                .is_some_and(|name| blueprint.canonical_name(layer.span.file_id, name) == theme)
        }) {
            found = true;
            for node in &layer.children {
                match node.tag.as_str() {
                    "tokens" => overlay.block(blueprint, node)?,
                    "import" if source.is_some() => return Err(unresolved_import(node)),
                    "style" | "layer" | "import" => {}
                    _ => overlay.token(blueprint, node)?,
                }
            }
        }
        if !found {
            return Err(invalid("", format!("unknown theme {theme:?}")));
        }
    } else if !has_tokens {
        return Err(invalid(
            "",
            "expected a top-level tokens block or a selected theme",
        ));
    }

    let mut document = Document::default();
    let mut active = BTreeMap::new();
    for layer in [&base, &overlay] {
        for (path, properties) in &layer.groups {
            document
                .groups
                .entry(path.clone())
                .or_default()
                .extend(properties.clone());
        }
        for (path, (name, node)) in &layer.tokens {
            if let Some((previous, _, _)) = active.insert(path, (name, *node, layer)) {
                check_collision(path, previous, name)?;
            }
        }
    }
    let names: BTreeSet<&str> = active.values().map(|(name, _, _)| name.as_str()).collect();
    for (path, (_, node, layer)) in active.iter() {
        let file = node.span.file_id;
        let text =
            source.or_else(|| std::str::from_utf8(blueprint.source_snapshot(file)?.bytes()).ok());
        let kind = layer
            .file_groups
            .get(&file)
            .map(|groups| super::inherited_kind(groups, path))
            .transpose()?
            .flatten();
        let merged_kind = document.inherited_kind(path)?;
        let token = read_token(blueprint, text, &names, path, node, kind, merged_kind)?;
        document.tokens.insert((*path).clone(), token);
    }
    Ok(document)
}

fn unresolved_import(node: &BlueprintNode) -> Error {
    let uri = node
        .arg(0)
        .and_then(BlueprintEntry::as_str)
        .unwrap_or_default();
    invalid(uri, "unresolved import: use fret_to_dtcg_with_provider")
}

fn check_collision(path: &str, previous: &str, name: &str) -> Result<(), Error> {
    if previous != name {
        return Err(invalid(
            path,
            format!("decoded name collision between {previous:?} and {name:?}"),
        ));
    }
    Ok(())
}

#[derive(Default)]
struct Layer<'a> {
    groups: BTreeMap<String, Object>,
    file_groups: BTreeMap<u32, BTreeMap<String, Object>>,
    tokens: BTreeMap<String, (String, &'a BlueprintNode)>,
}

impl<'a> Layer<'a> {
    fn block(&mut self, blueprint: &UiBlueprint, block: &'a BlueprintNode) -> Result<(), Error> {
        if let Some(metadata) = optional_text(block, GROUPS, "")? {
            let groups: BTreeMap<String, Object> = decode_json(metadata, "", GROUPS)?;
            let file = block.span.file_id;
            let scope = blueprint.namespace(file).replace("::", ".");
            let declaring = self.file_groups.entry(file).or_default();
            for (path, properties) in groups {
                validate_path(&path, true)?;
                let path = qualify(&scope, &path);
                declaring
                    .entry(path.clone())
                    .or_default()
                    .extend(properties.clone());
                self.groups.entry(path).or_default().extend(properties);
            }
        }
        for token in &block.children {
            self.token(blueprint, token)?;
        }
        Ok(())
    }

    fn token(&mut self, blueprint: &UiBlueprint, node: &'a BlueprintNode) -> Result<(), Error> {
        let name = node.tag.strip_prefix('$').unwrap_or(&node.tag);
        let name = blueprint
            .canonical_token(node.span.file_id, &format!("${name}"))
            .into_owned();
        let path = decode_symbol(&name)?;
        if let Some((previous, _)) = self.tokens.insert(path.clone(), (name.clone(), node)) {
            check_collision(&path, &previous, &name)?;
        }
        Ok(())
    }
}

fn read_token(
    blueprint: &UiBlueprint,
    source: Option<&str>,
    names: &BTreeSet<&str>,
    path: &str,
    node: &BlueprintNode,
    inherited: Option<Kind>,
    merged_kind: Option<Kind>,
) -> Result<Token, Error> {
    let entry = node
        .arg(0)
        .filter(|_| node.arg(1).is_none() && node.children.is_empty())
        .ok_or_else(|| invalid(path, "expected exactly one token value"))?;
    let mut properties: Object = optional_text(node, META, path)?
        .map(|text| decode_json(text, path, META))
        .transpose()?
        .unwrap_or_default();
    if let Some(kind) = optional_text(node, TYPE, path)? {
        properties.insert("$type".into(), json!(kind));
    }
    let original: Option<Value> = optional_text(node, ORIGINAL, path)?
        .map(|text| decode_json(text, path, ORIGINAL))
        .transpose()?;
    let preview: Option<Value> = optional_text(node, PREVIEW, path)?
        .map(|text| decode_json(text, path, PREVIEW))
        .transpose()?;
    let namespace = blueprint.namespace(entry.span.file_id);
    let value = if let PropExpr::Token(target) = &entry.value {
        let canonical = blueprint.canonical_token(entry.span.file_id, target);
        let symbol = if names.contains(canonical.as_ref()) {
            canonical.as_ref()
        } else if names.contains(target.as_str()) {
            target.as_str()
        } else {
            decode_symbol(&canonical)?;
            return Err(invalid(path, format!("unknown token {canonical:?}")));
        };
        let target = decode_symbol(symbol)?;
        if let Some(original) = &original
            && let Some(Reference::Pointer(pointer)) = Reference::read(original, path)?
            && let Some(previous) = pointer.token_path()
        {
            if namespace.is_empty() && previous == target {
                original.clone()
            } else {
                pointer.retarget(&target).as_value()
            }
        } else {
            json!(format!("{{{target}}}"))
        }
    } else {
        let expected = Kind::declared(&properties, path)?.or(inherited);
        let original = original.as_ref();
        let preview = preview.as_ref();
        let (kind, mut value) = read_literal(source, entry, expected, original, preview, path)?;
        if expected.is_none() || merged_kind != Some(kind) && !properties.contains_key("$type") {
            properties.insert("$type".into(), json!(kind));
        }
        if let (Some(original), Some(preview)) = (original, preview)
            && matches!(
                Reference::read(original, path)?,
                Some(Reference::Pointer(_))
            )
            && (value == *original
                || value::project(kind, &value, path)? == value::project(kind, preview, path)?)
        {
            value = original.clone();
        }
        if !namespace.is_empty() {
            qualify_references(&mut value, namespace, path)?;
        }
        value
    };
    let pointer_property = node
        .prop(REF_PROPERTY)
        .is_some_and(|entry| matches!(entry.value, PropExpr::Literal(UiValue::Bool(true))))
        && value.get("$ref").is_some();
    Ok(Token {
        properties,
        value,
        pointer_property,
    })
}

fn qualify_references(value: &mut Value, namespace: &str, path: &str) -> Result<(), Error> {
    let reference = Reference::read(value, path)?;
    *value = match reference {
        Some(Reference::Token(target)) => json!(format!(
            "{{{}}}",
            qualify(&namespace.replace("::", "."), &target)
        )),
        Some(Reference::Pointer(pointer)) => pointer.in_namespace(namespace).as_value(),
        None => {
            match value {
                Value::Array(values) => values
                    .iter_mut()
                    .try_for_each(|value| qualify_references(value, namespace, path))?,
                Value::Object(fields) => fields
                    .values_mut()
                    .try_for_each(|value| qualify_references(value, namespace, path))?,
                _ => {}
            }
            return Ok(());
        }
    };
    Ok(())
}

fn read_literal(
    source: Option<&str>,
    entry: &BlueprintEntry,
    expected: Option<Kind>,
    original: Option<&Value>,
    preview: Option<&Value>,
    path: &str,
) -> Result<(Kind, Value), Error> {
    use Kind::*;
    let annotation = entry.annotation.as_deref();
    if annotation == Some(JSON) {
        let kind = expected.ok_or_else(|| invalid(path, "a JSON token requires a dtcg-type"))?;
        let text = entry
            .as_str()
            .ok_or_else(|| invalid(path, "expected a quoted JSON payload"))?;
        return Ok((kind, decode_json(text, path, JSON)?));
    }
    let (kind, value) = match &entry.value {
        PropExpr::Literal(UiValue::Color(color)) => {
            let [r, g, b, a] = color.to_array().map(f64::from);
            let [r, g, b] =
                [r, g, b].map(|linear| value::byte_channel(value::linear_to_srgb(linear)));
            let rgba = [r, g, b, value::byte_channel(a)];
            let color = match original {
                Some(original) => value::edited_color(
                    rgba,
                    value::rgba(preview.unwrap_or(original), path)?,
                    original,
                ),
                _ => value::color_json(rgba),
            };
            (Color, color)
        }
        PropExpr::Literal(UiValue::Length(length)) => {
            let value = if let Some(unit @ ("px" | "rem")) = annotation {
                // `Length` is exposed through `UiValue` but its type lives in fret-core.
                let serialized: Value = serde_json::from_str(&serde_json::to_string(length)?)?;
                let tag = if unit == "px" { "Px" } else { "Rem" };
                json!({ "value": serialized[tag], "unit": unit })
            } else {
                quoted_unit(source, entry, &["px", "rem"], path)?
                    .ok_or_else(|| invalid(path, "dimension unit must be px or rem"))?
            };
            (Dimension, value)
        }
        PropExpr::Literal(UiValue::I64(number)) => {
            native_number((*number).into(), expected, original)
        }
        PropExpr::Literal(UiValue::U64(number)) => {
            native_number((*number).into(), expected, original)
        }
        PropExpr::Literal(UiValue::F64(number)) => {
            if let Some(unit @ ("ms" | "s")) = annotation {
                let number = if unit == "s" {
                    number / 1000.0
                } else {
                    *number
                };
                (Duration, json!({ "value": number, "unit": unit }))
            } else if let Some(quantity) = quoted_unit(source, entry, &["ms", "s"], path)? {
                (Duration, quantity)
            } else {
                let number = entry_source(source, entry)
                    .and_then(|source| source.parse::<serde_json::Number>().ok())
                    .or_else(|| serde_json::Number::from_f64(*number))
                    .ok_or_else(|| invalid(path, "expected a finite number"))?;
                native_number(number, expected, original)
            }
        }
        _ => {
            let text = entry
                .as_str()
                .ok_or_else(|| invalid(path, "expected a literal or a bare token reference"))?;
            match expected {
                Some(FontFamily) => {
                    let original = preview.or(original);
                    let value = if original.is_some_and(Value::is_string) {
                        json!(text)
                    } else {
                        value::read_family(text, original.is_some_and(Value::is_array), path)?
                    };
                    (FontFamily, value)
                }
                Some(kind @ (FontWeight | StrokeStyle)) => (kind, json!(text)),
                _ => (String, json!(text)),
            }
        }
    };
    if expected.is_some_and(|expected| expected != kind) {
        return Err(invalid(path, "token value does not match its DTCG type"));
    }
    Ok((kind, value))
}

fn native_number(number: Number, kind: Option<Kind>, original: Option<&Value>) -> (Kind, Value) {
    match kind {
        Some(Kind::Dimension) => (Kind::Dimension, json!({ "value": number, "unit": "px" })),
        Some(Kind::Duration) => (Kind::Duration, json!({ "value": number, "unit": "ms" })),
        Some(Kind::FontWeight) => {
            let value = match original {
                Some(original) if matches!(value::weight(original, ""), Ok(weight) if weight.as_f64() == number.as_f64()) => {
                    original.clone()
                }
                _ => Value::Number(number),
            };
            (Kind::FontWeight, value)
        }
        _ => (Kind::Number, Value::Number(number)),
    }
}

fn quoted_unit(
    source: Option<&str>,
    entry: &BlueprintEntry,
    units: &[&str],
    path: &str,
) -> Result<Option<Value>, Error> {
    let Some(raw) = entry_source(source, entry) else {
        return Ok(None);
    };
    if !raw.starts_with(['"', '#']) {
        return Ok(None);
    }
    // A name is decoded as text by the shared parser, without unit coercion.
    let blueprint = parse_blueprint(&format!("theme {raw} {{}}\n"))?;
    let text = blueprint
        .declarations("theme")
        .next()
        .and_then(|node| node.arg(0))
        .and_then(BlueprintEntry::as_str)
        .ok_or_else(|| invalid(path, "expected a quoted unit"))?;
    for &unit in units {
        if let Some(number) = text.strip_suffix(unit) {
            let numeric = serde_json::from_str::<Number>(number)
                .ok()
                .or_else(|| number.parse::<f64>().ok().and_then(Number::from_f64));
            if let Some(number) = numeric {
                return Ok(Some(json!({ "value": number, "unit": unit })));
            }
        }
    }
    Ok(None)
}

fn entry_source<'a>(source: Option<&'a str>, entry: &BlueprintEntry) -> Option<&'a str> {
    let start = entry.span.start;
    source?.get(start..start.checked_add(entry.span.len)?)
}

fn optional_text<'a>(
    node: &'a BlueprintNode,
    property: &str,
    path: &str,
) -> Result<Option<&'a str>, Error> {
    node.prop(property)
        .map(|entry| {
            entry
                .as_str()
                .ok_or_else(|| invalid(path, format!("{property} must be a literal string")))
        })
        .transpose()
}

fn property(output: &mut String, name: &str, value: &str) {
    output.push(' ');
    output.push_str(name);
    output.push('=');
    quote(output, value);
}

fn quote(output: &mut String, text: &str) {
    output.push('"');
    for ch in text.chars() {
        match ch {
            '"' => output.push_str("\\\""),
            '\\' => output.push_str("\\\\"),
            '\n' => output.push_str("\\n"),
            '\r' => output.push_str("\\r"),
            '\t' => output.push_str("\\t"),
            ch if ch.is_control()
                || matches!(ch, '\u{200e}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}') =>
            {
                write!(output, "\\u{{{:x}}}", u32::from(ch)).ok();
            }
            ch => output.push(ch),
        }
    }
    output.push('"');
}

fn needs_encoding(text: &str) -> bool {
    text.contains(['{', '}']) || text.starts_with('#') || text.starts_with("safe-") || {
        let split = text.find(|ch: char| !matches!(ch, '0'..='9' | '+' | '-' | '.' | 'e' | 'E'));
        split.is_some_and(|split| {
            let (number, unit) = text.split_at(split);
            matches!(
                unit,
                "px" | "rem" | "ms" | "s" | "%" | "vw" | "vh" | "vmin" | "vmax"
            ) && number.bytes().any(|byte| byte.is_ascii_digit())
        })
    }
}

fn escape_payload(text: &str) -> String {
    text.replace('%', "%25")
        .replace('{', "%7B")
        .replace('}', "%7D")
}

fn unescape_payload(text: &str) -> String {
    text.replace("%7B", "{")
        .replace("%7D", "}")
        .replace("%25", "%")
}

fn encoded_json(value: &impl serde::Serialize) -> Result<String, Error> {
    Ok(escape_payload(&serde_json::to_string(value)?))
}

fn decode_json<T: serde::de::DeserializeOwned>(
    text: &str,
    path: &str,
    field: &str,
) -> Result<T, Error> {
    serde_json::from_str(&unescape_payload(text))
        .map_err(|error| invalid(path, format!("invalid {field} JSON: {error}")))
}

fn native_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|ch| ch.is_alphanumeric() || matches!(ch, '-' | '_'))
}

fn encoded_segment(name: &str, reserved_root: bool) -> bool {
    !native_name(name)
        || !name.split('-').all(|part| {
            part.starts_with(|ch: char| ch == '_' || ch.is_alphabetic() || ch.is_ascii_digit())
        })
        || name.starts_with(ESCAPED_NAME)
        || reserved_root && matches!(name, "env" | "locale")
}

fn encode_path(path: &str) -> String {
    let mut output = String::new();
    for (index, name) in path.split('.').enumerate() {
        if index > 0 {
            output.push('.');
        }
        if encoded_segment(name, index == 0 && path.contains('.')) {
            output.push_str(ESCAPED_NAME);
            for byte in name.bytes() {
                write!(output, "{byte:02x}").ok();
            }
        } else {
            output.push_str(name);
        }
    }
    output
}

fn decode_path(path: &str) -> Result<String, Error> {
    if path.starts_with("env.") || path.starts_with("locale.") {
        return Err(invalid(path, "expected a local .fret token path"));
    }
    let mut output = String::new();
    for (index, name) in path.split('.').enumerate() {
        if index > 0 {
            output.push('.');
        }
        let decoded = name.strip_prefix(ESCAPED_NAME).and_then(decode_segment);
        let segment = decoded.as_deref().filter(|name| {
            super::validate_name(name, path).is_ok()
                && encoded_segment(name, index == 0 && path.contains('.'))
        });
        output.push_str(segment.unwrap_or(name));
    }
    validate_path(&output, false)?;
    Ok(output)
}

fn decode_symbol(symbol: &str) -> Result<String, Error> {
    let name = symbol.strip_prefix('$').unwrap_or(symbol);
    if let Some((namespace, local)) = name.rsplit_once("::") {
        let namespace = namespace.replace("::", ".");
        return Ok(qualify(&namespace, &decode_path(local)?));
    }
    decode_path(name)
}

fn qualify(scope: &str, path: &str) -> String {
    if path.is_empty() {
        scope.to_owned()
    } else {
        super::join(scope, path)
    }
}

fn decode_segment(text: &str) -> Option<String> {
    if text.is_empty()
        || !text.len().is_multiple_of(2)
        || !text
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        return None;
    }
    let bytes = (0..text.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&text[index..index + 2], 16).ok())
        .collect::<Option<Vec<_>>>()?;
    String::from_utf8(bytes).ok()
}
