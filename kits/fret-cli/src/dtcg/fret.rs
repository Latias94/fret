use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write,
};

use fret_data::{BlueprintEntry, BlueprintNode, PropExpr, UiBlueprint, UiValue};

use super::json::{self, Number, Value};
use super::reference::{Reference, ResolvedToken};
use super::value::{self, Kind, Projection};
use super::{Document, Error, Object, Token, invalid, validate_path};

const METADATA: &str = "dtcg-metadata";
const ESCAPED_NAME: &str = "dtcg-x";
const ESCAPED_THEME: &str = "dtcg_theme_";

#[derive(Default)]
struct BlockMetadata {
    groups: BTreeMap<String, Object>,
    tokens: BTreeMap<String, TokenMetadata>,
}

#[derive(Clone, Default)]
struct TokenMetadata {
    properties: Object,
    original: Option<Value>,
    preview: Option<Value>,
    pointer_property: bool,
    json: bool,
}

impl BlockMetadata {
    fn to_value(&self) -> Value {
        let mut map = Object::new();
        if !self.groups.is_empty() {
            let groups = self
                .groups
                .iter()
                .map(|(k, v)| (k.clone(), Value::Object(v.clone())))
                .collect();
            map.insert("groups".into(), Value::Object(groups));
        }
        if !self.tokens.is_empty() {
            let tokens = self
                .tokens
                .iter()
                .map(|(k, v)| (k.clone(), v.to_value()))
                .collect();
            map.insert("tokens".into(), Value::Object(tokens));
        }
        Value::Object(map)
    }

    fn from_str(raw: &str) -> Result<Self, String> {
        let Value::Object(map) = json::from_str(raw)? else {
            return Err("expected metadata object".into());
        };
        let mut out = Self::default();
        for (key, value) in map {
            match key.as_str() {
                "groups" => {
                    let Value::Object(groups) = value else {
                        return Err("groups must be an object".into());
                    };
                    for (name, group) in groups {
                        let Value::Object(props) = group else {
                            return Err(format!("group {name:?} must be an object"));
                        };
                        out.groups.insert(name, props);
                    }
                }
                "tokens" => {
                    let Value::Object(tokens) = value else {
                        return Err("tokens must be an object".into());
                    };
                    for (name, entry) in tokens {
                        out.tokens.insert(name, TokenMetadata::from_value(entry)?);
                    }
                }
                other => return Err(format!("unknown metadata field {other:?}")),
            }
        }
        Ok(out)
    }
}

impl TokenMetadata {
    fn to_value(&self) -> Value {
        let mut map = Object::new();
        if !self.properties.is_empty() {
            map.insert("properties".into(), Value::Object(self.properties.clone()));
        }
        if let Some(original) = &self.original {
            map.insert("original".into(), original.clone());
        }
        if let Some(preview) = &self.preview {
            map.insert("preview".into(), preview.clone());
        }
        if self.pointer_property {
            map.insert("pointer_property".into(), Value::Bool(true));
        }
        if self.json {
            map.insert("json".into(), Value::Bool(true));
        }
        Value::Object(map)
    }

    fn from_value(value: Value) -> Result<Self, String> {
        let Value::Object(map) = value else {
            return Err("token metadata must be an object".into());
        };
        let mut out = Self::default();
        for (key, val) in map {
            match key.as_str() {
                "properties" => {
                    let Value::Object(props) = val else {
                        return Err("properties must be an object".into());
                    };
                    out.properties = props;
                }
                "original" => out.original = Some(val),
                "preview" => out.preview = Some(val),
                "pointer_property" => {
                    out.pointer_property = val
                        .as_bool()
                        .ok_or_else(|| "pointer_property must be a bool".to_owned())?;
                }
                "json" => {
                    out.json = val
                        .as_bool()
                        .ok_or_else(|| "json must be a bool".to_owned())?;
                }
                other => return Err(format!("unknown token metadata field {other:?}")),
            }
        }
        Ok(out)
    }
}

pub(super) fn write_layer(
    output: &mut String,
    document: &Document,
    resolved: &BTreeMap<&str, ResolvedToken<'_>>,
    theme: Option<&str>,
    palette: Option<&str>,
) -> Result<(), Error> {
    let mut indent = "";
    if let Some(theme) = theme {
        if theme.trim().is_empty() {
            return Err(invalid("", "expected a nonempty theme name"));
        }
        output.push_str("theme ");
        output.push_str(&theme_name(theme));
        if let Some(palette) = palette {
            write!(output, " @theme(palette: {palette:?})").ok();
        }
        output.push_str(" {\n");
        indent = "    ";
    }
    writeln!(output, "{indent}@tokens {{").ok();
    let mut metadata = BlockMetadata {
        groups: document.groups.clone(),
        ..BlockMetadata::default()
    };
    for (path, token) in &document.tokens {
        write!(output, "{indent}    ").ok();
        if let Some(entry) = write_token(output, path, token, &resolved[path.as_str()])? {
            metadata.tokens.insert(encode_path(path), entry);
        }
        output.push('\n');
    }
    if !metadata.groups.is_empty() || !metadata.tokens.is_empty() {
        write!(output, "{indent}    {METADATA}: ").ok();
        quote(output, &json::to_string(&metadata.to_value()));
        output.push('\n');
    }
    output.push_str(indent);
    output.push_str("}\n");
    if theme.is_some() {
        output.push_str("}\n");
    }
    Ok(())
}

fn write_token(
    output: &mut String,
    path: &str,
    token: &Token,
    resolved: &ResolvedToken<'_>,
) -> Result<Option<TokenMetadata>, Error> {
    write!(output, "{}: ", encode_path(path)).ok();
    let kind = resolved.kind;
    let reference = Reference::read(&token.value, path)?;
    let mut metadata = TokenMetadata {
        properties: token.properties.clone(),
        pointer_property: token.pointer_property,
        ..TokenMetadata::default()
    };
    if let Some(target) = resolved.alias {
        write!(output, "$({})", encode_path(target)).ok();
        if matches!(reference, Some(Reference::Pointer(_))) {
            metadata.original = Some(token.value.clone());
        }
    } else {
        match value::project(kind, &resolved.value, path)? {
            Projection::Number(number) => output.push_str(&number.to_string()),
            Projection::Text(text)
                if matches!(kind, Kind::Color | Kind::Dimension | Kind::Duration) =>
            {
                output.push_str(&text);
            }
            Projection::Text(text) => quote(output, &text),
            Projection::Json => {
                metadata.json = true;
                quote(output, &json::to_string(&token.value));
            }
        }
        if !metadata.json {
            let keep_preview = reference.is_some()
                || kind == Kind::Color && value::rgba(&token.value, path).is_err();
            if keep_preview {
                metadata.preview = Some(resolved.value.as_ref().clone());
            }
            if keep_preview
                || kind == Kind::Color
                || matches!(kind, Kind::FontFamily | Kind::FontWeight) && !token.value.is_number()
            {
                metadata.original = Some(token.value.clone());
            }
        }
    }
    Ok((!metadata.properties.is_empty()
        || metadata.original.is_some()
        || metadata.pointer_property
        || metadata.json)
        .then_some(metadata))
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
                .is_some_and(|name| {
                    let name = blueprint.canonical_name(layer.span.file_id, name);
                    name == theme || name == theme_name(theme) || display_theme_name(&name) == theme
                })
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
        let token = read_token(
            blueprint,
            text,
            &names,
            path,
            node,
            TokenRead {
                inherited: kind,
                merged_kind,
                metadata: layer.metadata.get(&(file, node.tag.as_str())),
            },
        )?;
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
    metadata: BTreeMap<(u32, &'a str), TokenMetadata>,
}

impl<'a> Layer<'a> {
    fn block(&mut self, blueprint: &UiBlueprint, block: &'a BlueprintNode) -> Result<(), Error> {
        if let Some(metadata) = block
            .children
            .iter()
            .find(|node| node.tag.trim_start_matches('$') == METADATA)
        {
            let raw = metadata
                .arg(0)
                .and_then(BlueprintEntry::as_str)
                .ok_or_else(|| invalid(METADATA, "expected a metadata string"))?;
            let metadata = BlockMetadata::from_str(raw)
                .map_err(|error| invalid(METADATA, format!("invalid metadata JSON: {error}")))?;
            let file = block.span.file_id;
            let scope = blueprint.namespace(file).replace("::", ".");
            let declaring = self.file_groups.entry(file).or_default();
            for (path, properties) in metadata.groups {
                validate_path(&path, true)?;
                let path = qualify(&scope, &path);
                declaring
                    .entry(path.clone())
                    .or_default()
                    .extend(properties.clone());
                self.groups.entry(path).or_default().extend(properties);
            }
            for token in &block.children {
                if let Some(entry) = metadata.tokens.get(token.tag.trim_start_matches('$')) {
                    self.metadata
                        .insert((file, token.tag.as_str()), entry.clone());
                }
            }
        }
        for token in &block.children {
            if token.tag.trim_start_matches('$') != METADATA {
                self.token(blueprint, token)?;
            }
        }
        Ok(())
    }

    fn token(&mut self, blueprint: &UiBlueprint, node: &'a BlueprintNode) -> Result<(), Error> {
        let name = qualified_source_token(blueprint, node.span.file_id, &node.tag);
        let path = decode_symbol(&name)?;
        if let Some((previous, _)) = self.tokens.insert(path.clone(), (name.clone(), node)) {
            check_collision(&path, &previous, &name)?;
        }
        Ok(())
    }
}

struct TokenRead<'a> {
    inherited: Option<Kind>,
    merged_kind: Option<Kind>,
    metadata: Option<&'a TokenMetadata>,
}

fn read_token(
    blueprint: &UiBlueprint,
    source: Option<&str>,
    names: &BTreeSet<&str>,
    path: &str,
    node: &BlueprintNode,
    context: TokenRead<'_>,
) -> Result<Token, Error> {
    let entry = node
        .arg(0)
        .filter(|_| node.arg(1).is_none() && node.children.is_empty())
        .ok_or_else(|| invalid(path, "expected exactly one token value"))?;
    let default = TokenMetadata::default();
    let metadata = context.metadata.unwrap_or(&default);
    let mut properties = metadata.properties.clone();
    let original = metadata.original.as_ref();
    let preview = metadata.preview.as_ref();
    let namespace = blueprint.namespace(entry.span.file_id);
    let value = if let PropExpr::Token(target) = &entry.value {
        let canonical = qualified_source_token(blueprint, entry.span.file_id, target);
        let symbol = if names.contains(canonical.as_str()) {
            canonical.as_str()
        } else if names.contains(target.as_str()) {
            target.as_str()
        } else {
            decode_symbol(&canonical)?;
            return Err(invalid(path, format!("unknown token {canonical:?}")));
        };
        let target = decode_symbol(symbol)?;
        if let Some(original) = original
            && let Some(Reference::Pointer(pointer)) = Reference::read(original, path)?
            && let Some(previous) = pointer.token_path()
        {
            if namespace.is_empty() && previous == target {
                original.clone()
            } else {
                pointer.retarget(&target).as_value()
            }
        } else {
            Value::from(format!("{{{target}}}"))
        }
    } else {
        let expected = Kind::declared(&properties, path)?.or(context.inherited);
        let (kind, mut value) = if metadata.json {
            let kind =
                expected.ok_or_else(|| invalid(path, "a JSON token requires a DTCG type"))?;
            let raw = entry
                .as_str()
                .ok_or_else(|| invalid(path, "expected a quoted JSON payload"))?;
            (
                kind,
                json::from_str(raw)
                    .map_err(|error| invalid(path, format!("invalid token JSON: {error}")))?,
            )
        } else {
            read_literal(source, entry, expected, original, preview, path)?
        };
        if expected.is_none()
            || context.merged_kind != Some(kind) && !properties.contains_key("$type")
        {
            properties.insert("$type".into(), Value::from(kind.as_str()));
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
    let pointer_property = metadata.pointer_property && value.get("$ref").is_some();
    Ok(Token {
        properties,
        value,
        pointer_property,
    })
}

fn qualify_references(value: &mut Value, namespace: &str, path: &str) -> Result<(), Error> {
    let reference = Reference::read(value, path)?;
    *value = match reference {
        Some(Reference::Token(target)) => Value::from(format!(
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
        PropExpr::Expression(raw) => (
            Color,
            value::read_color_expression(raw, path)?
                .ok_or_else(|| invalid(path, "expected a literal or a bare token reference"))?,
        ),
        PropExpr::Literal(UiValue::Length(_)) => {
            let value = literal_unit(source, entry, &["px", "rem"])?
                .ok_or_else(|| invalid(path, "dimension unit must be px or rem"))?;
            (Dimension, value)
        }
        PropExpr::Literal(UiValue::I64(number)) => {
            number_token((*number).into(), expected, original)
        }
        PropExpr::Literal(UiValue::U64(number)) => {
            number_token((*number).into(), expected, original)
        }
        PropExpr::Literal(UiValue::F64(number)) => {
            if let Some(quantity) = literal_unit(source, entry, &["ms", "s"])? {
                (Duration, quantity)
            } else {
                let number = entry_source(source, entry)
                    .and_then(|source| source.parse::<json::Number>().ok())
                    .or_else(|| json::Number::from_f64(*number))
                    .ok_or_else(|| invalid(path, "expected a finite number"))?;
                number_token(number, expected, original)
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
                        Value::from(text)
                    } else {
                        value::read_family(text, original.is_some_and(Value::is_array), path)?
                    };
                    (FontFamily, value)
                }
                Some(kind @ (FontWeight | StrokeStyle)) => (kind, Value::from(text)),
                _ => (String, Value::from(text)),
            }
        }
    };
    if expected.is_some_and(|expected| expected != kind) {
        return Err(invalid(path, "token value does not match its DTCG type"));
    }
    Ok((kind, value))
}

fn number_token(number: Number, kind: Option<Kind>, original: Option<&Value>) -> (Kind, Value) {
    match kind {
        Some(Kind::Dimension) => (
            Kind::Dimension,
            json::obj([
                ("value", Value::Number(number)),
                ("unit", Value::from("px")),
            ]),
        ),
        Some(Kind::Duration) => (
            Kind::Duration,
            json::obj([
                ("value", Value::Number(number)),
                ("unit", Value::from("ms")),
            ]),
        ),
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

fn literal_unit(
    source: Option<&str>,
    entry: &BlueprintEntry,
    units: &[&str],
) -> Result<Option<Value>, Error> {
    let Some(raw) = entry_source(source, entry) else {
        return Ok(None);
    };
    for &unit in units {
        if let Some(number) = raw.strip_suffix(unit) {
            let numeric = number
                .parse::<Number>()
                .ok()
                .or_else(|| number.parse::<f64>().ok().and_then(Number::from_f64));
            if let Some(number) = numeric {
                return Ok(Some(json::obj([
                    ("value", Value::Number(number)),
                    ("unit", Value::from(unit)),
                ])));
            }
        }
    }
    Ok(None)
}

fn entry_source<'a>(source: Option<&'a str>, entry: &BlueprintEntry) -> Option<&'a str> {
    let start = entry.span.start;
    source?.get(start..start.checked_add(entry.span.len)?)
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

fn valid_token_segment(name: &str) -> bool {
    name.starts_with(|ch: char| ch.is_ascii_lowercase())
        && name.split('-').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        })
}

fn encoded_segment(name: &str, reserved_root: bool) -> bool {
    !valid_token_segment(name)
        || name.starts_with(ESCAPED_NAME)
        || name == METADATA
        || reserved_root && matches!(name, "env" | "locale")
}

fn theme_name(name: &str) -> String {
    if name.starts_with(|ch: char| ch.is_ascii_lowercase())
        && name.split('_').all(|segment| {
            !segment.is_empty()
                && segment
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        })
        && !name.starts_with(ESCAPED_THEME)
        && !matches!(name, "true" | "false" | "null")
    {
        return name.to_owned();
    }
    let mut encoded = ESCAPED_THEME.to_owned();
    for byte in name.bytes() {
        write!(encoded, "{byte:02x}").ok();
    }
    encoded
}

pub(super) fn display_theme_name(name: &str) -> String {
    let (scope, local) = name.rsplit_once("::").unwrap_or(("", name));
    let decoded = local.strip_prefix(ESCAPED_THEME).and_then(decode_segment);
    match decoded.filter(|decoded| theme_name(decoded) == local) {
        Some(decoded) if scope.is_empty() => decoded,
        Some(decoded) => format!("{scope}::{decoded}"),
        None => name.to_owned(),
    }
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

fn qualified_source_token(blueprint: &UiBlueprint, file_id: u32, raw: &str) -> String {
    let local = raw.strip_prefix('$').unwrap_or(raw);
    let namespace = blueprint.namespace(file_id);
    if namespace.is_empty() || local.starts_with("env.") || local.starts_with("locale.") {
        format!("${local}")
    } else {
        format!("${namespace}::{local}")
    }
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
