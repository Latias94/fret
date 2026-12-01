//! Converts a design token document and a `.fret` token layer.
//!
//! Scalar tokens use Fret literals and aliases. Composite tokens use a quoted JSON
//! payload with a `(dtcg-json)` annotation. The transport escapes `%`, `{`, and `}`
//! so the blueprint parser sees a literal instead of a binding. Named `dtcg-*`
//! properties carry group metadata, explicit types, and any original scalar data
//! that the native Fret representation would otherwise lose.

mod fret;
mod group;
mod reference;
mod value;

use std::collections::BTreeMap;

use fret_data::{
    asset::{AssetProvider, AssetUri, LoadOutcome, load_blueprint},
    parse_blueprint,
};
use serde_json::{Map, Value};
use thiserror::Error;

use value::Kind;

type Object = Map<String, Value>;

/// A malformed document or a token that cannot be represented by this converter.
#[derive(Debug, Error)]
pub enum Error {
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Blueprint(#[from] fret_data::BlueprintError),
    #[error("{path}: {message}")]
    Invalid { path: String, message: String },
}

/// Imports DTCG tokens into a base `tokens` block or into the given named theme.
///
/// Groups are expanded so every inherited token has a runtime declaration.
/// Whole-token references remain live aliases. Component references use their
/// resolved value in Fret and retain their pointer for DTCG export.
pub fn dtcg_to_fret(source: &str, theme: Option<&str>) -> Result<String, Error> {
    let json = serde_json::from_str(source)?;
    let mut document = Document::default();
    document.read_group(group::expand(&json)?.as_ref(), "")?;
    document.validate()?;
    let resolved = reference::compile(&document, &json)?;
    fret::write(&document, &resolved, theme)
}

/// Exports base tokens, optionally overlaid by the named theme, as DTCG JSON.
///
/// Operates on the declarations in `source`. All referenced tokens must be present
/// in the selected layers of the document.
pub fn fret_to_dtcg(source: &str, theme: Option<&str>) -> Result<String, Error> {
    export(fret::read(&parse_blueprint(source)?, Some(source), theme)?)
}

/// Loads the entry and its imports, then exports its base tokens and optional named theme.
/// Import aliases become nested DTCG groups. Pending assets produce an error with their URIs.
pub fn fret_to_dtcg_with_provider(
    provider: &mut dyn AssetProvider,
    root: &AssetUri,
    theme: Option<&str>,
) -> Result<String, Error> {
    match load_blueprint(provider, root)? {
        LoadOutcome::Ready(blueprint) => export(fret::read(&blueprint, None, theme)?),
        LoadOutcome::Pending { uris, .. } => Err(invalid(
            root.as_str(),
            format!(
                "pending assets: {}",
                uris.iter()
                    .map(AssetUri::as_str)
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        )),
    }
}

fn export(document: Document) -> Result<String, Error> {
    document.validate()?;
    let json = document.to_json()?;
    reference::compile(&document, &json)?;
    let mut output = serde_json::to_string_pretty(&json)?;
    output.push('\n');
    Ok(output)
}

#[derive(Default)]
struct Document {
    groups: BTreeMap<String, Object>,
    tokens: BTreeMap<String, Token>,
}

struct Token {
    properties: Object,
    value: Value,
    pointer_property: bool,
}

impl Document {
    fn read_group(&mut self, group: &Object, path: &str) -> Result<(), Error> {
        let mut properties = Object::new();
        let mut has_children = false;
        for (key, item) in group {
            if key.starts_with('$') && key != "$root" {
                properties.insert(key.clone(), item.clone());
                continue;
            }
            has_children = true;
            let child = join(path, key);
            validate_name(key, &child)?;
            let item = object(item, &child, "expected a token or group object")?;
            let token = if let Some(value) = item.get("$value") {
                if item.contains_key("$ref") {
                    return Err(invalid(&child, "a token cannot have both $value and $ref"));
                }
                Some((value.clone(), false))
            } else {
                item.get("$ref")
                    .map(|pointer| (serde_json::json!({ "$ref": pointer }), true))
            };
            if let Some((value, pointer_property)) = token {
                let properties = item
                    .iter()
                    .filter(|(key, _)| !matches!(key.as_str(), "$value" | "$ref"))
                    .map(|(key, value)| (key.clone(), value.clone()))
                    .collect();
                self.tokens.insert(
                    child,
                    Token {
                        properties,
                        value,
                        pointer_property,
                    },
                );
            } else if key == "$root" {
                return Err(invalid(&child, "$root must be a token"));
            } else {
                self.read_group(item, &child)?;
            }
        }
        if !properties.is_empty() || !has_children && !path.is_empty() {
            self.groups.insert(path.to_owned(), properties);
        }
        Ok(())
    }

    fn inherited_kind(&self, path: &str) -> Result<Option<Kind>, Error> {
        inherited_kind(&self.groups, path)
    }

    fn validate(&self) -> Result<(), Error> {
        for (path, properties) in &self.groups {
            validate_path(path, true)?;
            validate_properties(path, properties)?;
        }
        for (path, token) in &self.tokens {
            validate_path(path, false)?;
            validate_properties(path, &token.properties)?;
        }
        Ok(())
    }

    fn to_json(&self) -> Result<Value, Error> {
        let mut root = Object::new();
        for (path, properties) in &self.groups {
            group_at(&mut root, path)?.extend(properties.clone());
        }
        for (path, token) in &self.tokens {
            let (group, name) = path.rsplit_once('.').unwrap_or(("", path.as_str()));
            let parent = group_at(&mut root, group)?;
            if parent.contains_key(name) {
                return Err(invalid(path, "a token and a group share this path"));
            }
            let mut object = token.properties.clone();
            if token.pointer_property {
                let pointer = token
                    .value
                    .get("$ref")
                    .ok_or_else(|| invalid(path, "expected a JSON Pointer reference"))?;
                object.insert("$ref".into(), pointer.clone());
            } else {
                object.insert("$value".into(), token.value.clone());
            }
            parent.insert(name.to_owned(), Value::Object(object));
        }
        Ok(Value::Object(root))
    }
}

fn inherited_kind(
    groups: &BTreeMap<String, Object>,
    mut path: &str,
) -> Result<Option<Kind>, Error> {
    while !path.is_empty() {
        path = path.rsplit_once('.').map_or("", |(group, _)| group);
        if let Some(properties) = groups.get(path)
            && let Some(kind) = Kind::declared(properties, path)?
        {
            return Ok(Some(kind));
        }
    }
    Ok(None)
}

fn group_at<'a>(root: &'a mut Object, path: &str) -> Result<&'a mut Object, Error> {
    let mut group = root;
    if !path.is_empty() {
        for name in path.split('.') {
            group = group
                .entry(name.to_owned())
                .or_insert_with(|| Value::Object(Object::new()))
                .as_object_mut()
                .filter(|child| !child.contains_key("$value") && !child.contains_key("$ref"))
                .ok_or_else(|| invalid(path, "a token and a group share this path"))?;
        }
    }
    Ok(group)
}

fn validate_properties(path: &str, properties: &Object) -> Result<(), Error> {
    Kind::declared(properties, path)?;
    for (key, value) in properties {
        let expected = match key.as_str() {
            "$description" if !value.is_string() => "a string",
            "$extensions" if !value.is_object() => "an object",
            "$deprecated" if !value.is_boolean() && !value.is_string() => "a boolean or string",
            "$extends" => return Err(invalid(path, "$extends only applies to JSON groups")),
            "$value" | "$ref" | "$root" => {
                return Err(invalid(path, format!("unexpected {key} property")));
            }
            key if !key.starts_with('$') => {
                return Err(invalid(
                    path,
                    format!("unexpected child {key:?} on a token"),
                ));
            }
            _ => continue,
        };
        return Err(invalid(path, format!("{key} must be {expected}")));
    }
    Ok(())
}

fn validate_path(path: &str, group: bool) -> Result<(), Error> {
    if group && path.is_empty() {
        return Ok(());
    }
    let mut segments = path.split('.').peekable();
    while let Some(part) = segments.next() {
        validate_name(part, path)?;
        if part == "$root" && (group || segments.peek().is_some()) {
            return Err(invalid(path, "$root may only name a token"));
        }
    }
    Ok(())
}

fn validate_name(name: &str, path: &str) -> Result<(), Error> {
    if name == "$root"
        || !name.is_empty() && !name.starts_with('$') && !name.contains(['.', '{', '}'])
    {
        Ok(())
    } else {
        Err(invalid(
            path,
            format!("invalid token path segment {name:?}"),
        ))
    }
}

fn join(prefix: &str, name: &str) -> String {
    if prefix.is_empty() {
        name.to_owned()
    } else {
        format!("{prefix}.{name}")
    }
}

fn object<'a>(value: &'a Value, path: &str, message: &'static str) -> Result<&'a Object, Error> {
    value.as_object().ok_or_else(|| invalid(path, message))
}

fn invalid(path: &str, message: impl Into<String>) -> Error {
    Error::Invalid {
        path: if path.is_empty() { "<root>" } else { path }.to_owned(),
        message: message.into(),
    }
}
