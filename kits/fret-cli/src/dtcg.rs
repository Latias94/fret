//! Converts a design token document and a `.fret` token layer.
//!
//! Scalar tokens use Fret literals and aliases. Composite tokens use quoted JSON.
//! The `dtcg-metadata` doc comment identifies composite payloads and carries group metadata,
//! explicit types, and any original scalar data that Fret literals would otherwise lose.
//! Wide-gamut colors use mountable sRGB literals and retain their original components
//! and alpha in the round-trip metadata.

mod fret;
mod group;
mod json;
mod migration;
mod modes;
mod reference;
#[doc(hidden)]
pub mod source;
mod value;

use std::collections::BTreeMap;

use fret_data::asset::{AssetProvider, AssetUri};
use fret_render::Color;
use thiserror::Error;

use json::{Object, Value};
use value::Kind;

/// A malformed document or a token that cannot be represented by this converter.
#[derive(Debug, Error)]
pub enum Error {
    #[error("invalid JSON: {0}")]
    Json(String),
    #[error("{path}: {message}")]
    Invalid { path: String, message: String },
}

/// Imports DTCG tokens into a typed schema and any supplied modes into derived themes.
///
/// Groups are expanded so every inherited token has a runtime declaration.
/// Whole-token references remain live aliases. Component references use their
/// resolved value in Fret and retain their pointer for DTCG export.
/// A supplied theme selects one mode, or names the layer of a single-mode document.
/// Color values use DTCG color objects. Use [`migrate_dtcg_to_fret`] for legacy exports.
pub fn dtcg_to_fret(source: &str, theme: Option<&str>) -> Result<String, Error> {
    import(source, theme, false)
}

/// Imports a legacy token export and upgrades typed hex colors to sRGB DTCG objects.
///
/// This is the migration entry point used by `fret tokens dtcg-to-fret`. Theme
/// selection follows [`dtcg_to_fret`]. Color strings may use six or eight hex digits.
pub fn migrate_dtcg_to_fret(source: &str, theme: Option<&str>) -> Result<String, Error> {
    import(source, theme, true)
}

fn import(source: &str, theme: Option<&str>, migrate_legacy_colors: bool) -> Result<String, Error> {
    let raw = json::from_str(source).map_err(Error::Json)?;
    let modes::Documents {
        mut base,
        mut modes,
    } = modes::read(raw)?;
    let mut output = String::from("@fret(1)\n");
    if let Some(theme) = theme {
        let selected = if modes.is_empty() {
            &mut base
        } else {
            modes
                .get_mut(theme)
                .ok_or_else(|| invalid("", format!("unknown mode {theme:?}")))?
        };
        import_layer(selected, migrate_legacy_colors)?.write_mode(&mut output, theme, None)?;
    } else {
        let base = import_layer(&mut base, migrate_legacy_colors)?;
        if modes.is_empty() || !base.is_empty() {
            base.write_schema(&mut output, fret::SCHEMA);
        }
        for (name, mode) in &mut modes {
            import_layer(mode, migrate_legacy_colors)
                .and_then(|mode| mode.write_mode(&mut output, name, Some(&base)))
                .map_err(|error| invalid(name, error.to_string()))?;
        }
    }
    source::parse(&output, "<generated tokens>")?;
    Ok(output)
}

fn import_layer(
    json: &mut Value,
    migrate_legacy_colors: bool,
) -> Result<fret::AuthoredLayer, Error> {
    let mut document = Document::default();
    document.read_group(group::expand(json)?.as_ref(), "")?;
    document.validate()?;
    if migrate_legacy_colors {
        migration::upgrade_colors(&mut document, json)?;
    }
    let resolved = reference::compile(&document, json)?;
    fret::AuthoredLayer::new(&document, &resolved)
}

/// Exports base tokens, optionally overlaid by the named theme, as DTCG JSON.
///
/// Operates on the declarations in `source`. All referenced tokens must be present
/// in the selected layers of the document.
pub fn fret_to_dtcg(source: &str, theme: Option<&str>) -> Result<String, Error> {
    let uri = AssetUri::new("src/tokens.fret").map_err(|error| invalid("", error.to_string()))?;
    let modules = BTreeMap::from([(uri.clone(), source::standalone(source)?)]);
    export(fret::Interchange::new(&uri, &modules)?.read(theme, &modules)?)
}

/// Loads the entry and its imports, then exports its base tokens and optional named theme.
/// Import aliases become nested DTCG groups. Overlapping schemas use their token aliases or
/// declaration names as additional groups. Pending assets produce an error with their URIs.
pub fn fret_to_dtcg_with_provider(
    provider: &mut dyn AssetProvider,
    root: &AssetUri,
    theme: Option<&str>,
) -> Result<String, Error> {
    let (entry, modules) = source::load_entry(provider, root)?;
    export(fret::Interchange::new(&entry, &modules)?.read(theme, &modules)?)
}

/// Exports base tokens and each named token theme in `$extensions.fret.modes`.
///
/// Each mode is a DTCG document with the theme overlaid onto the base declarations.
/// The base tokens remain available to consumers that read the core DTCG format.
pub fn fret_to_dtcg_modes_with_provider(
    provider: &mut dyn AssetProvider,
    root: &AssetUri,
) -> Result<String, Error> {
    let (entry, modules) = source::load_entry(provider, root)?;
    let interchange = fret::Interchange::new(&entry, &modules)?;
    let mut modes = Object::new();
    for (name, id) in interchange.visible_themes() {
        let mode = interchange.read_visible(Some(id), &modules)?;
        modes.insert(name, export_json(mode)?);
    }
    let mut base = if !modes.is_empty() && !interchange.has_visible_base() {
        Value::Object(Object::new())
    } else {
        export_json(interchange.read_visible(None, &modules)?)?
    };
    modes::attach(&mut base, modes)?;
    Ok(format!("{}\n", json::to_string_pretty(&base)))
}

#[doc(hidden)]
#[derive(Debug)]
pub struct ColorLayer {
    pub theme: String,
    pub high_contrast: bool,
    pub namespace: String,
    pub slots: BTreeMap<String, ColorSlot>,
}

#[doc(hidden)]
#[derive(Debug)]
pub struct ColorSlot {
    pub uri: AssetUri,
    pub start: u32,
    pub end: u32,
    pub line: usize,
    pub column: usize,
    pub color: Option<Color>,
}

#[doc(hidden)]
pub fn color_layers(
    root: &AssetUri,
    modules: &BTreeMap<AssetUri, source::Module>,
) -> Result<Vec<ColorLayer>, Error> {
    fret::Interchange::new(root, modules)?.color_layers(modules)
}

fn export(document: Document) -> Result<String, Error> {
    Ok(format!(
        "{}\n",
        json::to_string_pretty(&export_json(document)?)
    ))
}

fn export_json(document: Document) -> Result<Value, Error> {
    document.validate()?;
    let json = document.to_json()?;
    reference::compile(&document, &json)?;
    Ok(json)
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
                    .map(|pointer| (json::obj([("$ref", pointer.clone())]), true))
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
