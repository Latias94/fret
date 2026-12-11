use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    fmt::Write,
};

use fret_data::asset::AssetUri;
use fret_render::Color;
use fret_tooling::syntax::{
    SyntaxKind, SyntaxNode,
    ast::{self, AstNode},
    decode_string_literal, is_value_name,
};

use super::json::{self, Number, Value};
use super::reference::{MAX_REFERENCE_DEPTH, Reference, ResolvedToken};
use super::source::{Module, color_probe, position};
use super::value::{self, Kind, Projection};
use super::{ColorLayer, ColorSlot, Document, Error, Object, Token, invalid, join, validate_path};

pub(super) const SCHEMA: &str = "DtcgTokens";
const MODE_SCHEMA: &str = "DtcgMode";
const METADATA: &str = "/// dtcg-metadata: ";
const ESCAPED_THEME: &str = "dtcg_theme_";

#[derive(Clone, Default)]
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

pub(super) struct AuthoredLayer {
    fields: BTreeMap<String, AuthoredField>,
    metadata: BlockMetadata,
}

struct AuthoredField {
    ty: &'static str,
    value: String,
    alias: bool,
}

impl AuthoredLayer {
    pub(super) fn new(
        document: &Document,
        resolved: &BTreeMap<&str, ResolvedToken<'_>>,
    ) -> Result<Self, Error> {
        let mut metadata = BlockMetadata {
            groups: document.groups.clone(),
            ..BlockMetadata::default()
        };
        let mut fields = BTreeMap::new();
        for (path, token) in &document.tokens {
            let resolved = &resolved[path.as_str()];
            let (field, token_metadata) = write_token(path, token, resolved)?;
            fields.insert(path.clone(), field);
            if let Some(token_metadata) = token_metadata {
                metadata.tokens.insert(path.clone(), token_metadata);
            }
        }
        Ok(Self { fields, metadata })
    }

    pub(super) fn is_empty(&self) -> bool {
        self.fields.is_empty() && self.metadata.groups.is_empty()
    }

    pub(super) fn write_schema(&self, output: &mut String, schema: &str) {
        output.push('\n');
        self.write_metadata(output);
        writeln!(output, "export tokens {schema} {{").ok();
        self.write_fields(output, schema, true);
        output.push_str("}\n");
    }

    pub(super) fn write_mode(
        &self,
        output: &mut String,
        name: &str,
        base: Option<&Self>,
    ) -> Result<(), Error> {
        if name.trim().is_empty() {
            return Err(invalid("", "expected a nonempty theme name"));
        }
        let name = theme_name(name);
        if base.is_some_and(|base| {
            base.fields
                .iter()
                .map(|(path, field)| (path, field.ty))
                .eq(self.fields.iter().map(|(path, field)| (path, field.ty)))
        }) {
            output.push('\n');
            self.write_metadata(output);
            writeln!(output, "export theme {name} for {SCHEMA} {{").ok();
            self.write_fields(output, SCHEMA, false);
            output.push_str("}\n");
        } else {
            // Modes with different slot shapes need their own typed schema.
            let schema = encode_name(MODE_SCHEMA, &name);
            self.write_schema(output, &schema);
            writeln!(output, "\nexport theme {name} for {schema} {{}}").ok();
        }
        Ok(())
    }

    fn write_metadata(&self, output: &mut String) {
        if !self.metadata.groups.is_empty() || !self.metadata.tokens.is_empty() {
            output.push_str(METADATA);
            quote(output, &json::to_string(&self.metadata.to_value()));
            output.push('\n');
        }
    }

    fn write_fields(&self, output: &mut String, schema: &str, typed: bool) {
        let mut open = Vec::<&str>::new();
        for (path, field) in &self.fields {
            let segments: Vec<_> = path.split('.').collect();
            let Some((&leaf, groups)) = segments.split_last() else {
                continue;
            };
            let common = open.iter().zip(groups).take_while(|(a, b)| a == b).count();
            close_groups(output, &mut open, common);
            for &group in &groups[common..] {
                output.push_str(&"    ".repeat(open.len() + 1));
                write_key(output, group);
                output.push_str(" {\n");
                open.push(group);
            }
            output.push_str(&"    ".repeat(open.len() + 1));
            write_key(output, leaf);
            if typed {
                write!(output, ": {}", field.ty).ok();
            }
            output.push_str(" = ");
            if field.alias {
                write!(output, "${schema}").ok();
            }
            writeln!(output, "{}", field.value).ok();
        }
        close_groups(output, &mut open, 0);
    }
}

fn close_groups(output: &mut String, open: &mut Vec<&str>, depth: usize) {
    while open.len() > depth {
        output.push_str(&"    ".repeat(open.len()));
        output.push_str("}\n");
        open.pop();
    }
}

fn write_key(output: &mut String, key: &str) {
    if is_value_name(key) {
        output.push_str(key);
    } else {
        quote(output, key);
    }
}

fn write_token(
    path: &str,
    token: &Token,
    resolved: &ResolvedToken<'_>,
) -> Result<(AuthoredField, Option<TokenMetadata>), Error> {
    let mut output = String::new();
    let kind = resolved.kind;
    let reference = Reference::read(&token.value, path)?;
    let mut metadata = TokenMetadata {
        properties: token.properties.clone(),
        pointer_property: token.pointer_property,
        ..TokenMetadata::default()
    };
    if let Some(target) = resolved.alias {
        for key in target.split('.') {
            if is_value_name(key) {
                write!(output, ".{key}").ok();
            } else {
                output.push('[');
                quote(&mut output, key);
                output.push(']');
            }
        }
        if matches!(reference, Some(Reference::Pointer(_))) {
            metadata.original = Some(token.value.clone());
        }
    } else {
        let projection = if kind == Kind::Dimension && logical_pixels(&token.properties) {
            let value = resolved
                .value
                .get("value")
                .and_then(Value::as_number)
                .ok_or_else(|| invalid(path, "the dp extension requires a numeric dimension"))?;
            if resolved.value.get("unit").and_then(Value::as_str) != Some("px") {
                return Err(invalid(path, "the dp extension requires a px dimension"));
            }
            Projection::Text(format!("{}dp", value.fret_literal()))
        } else {
            value::project(kind, &resolved.value, path)?
        };
        match projection {
            Projection::Number(number) => output.push_str(&number.fret_literal()),
            Projection::Text(text)
                if matches!(kind, Kind::Color | Kind::Dimension | Kind::Duration) =>
            {
                output.push_str(&text);
            }
            Projection::Text(text) => quote(&mut output, &text),
            Projection::Json => {
                metadata.json = true;
                quote(&mut output, &json::to_string(&token.value));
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
                || value::uses_exponent(kind, &token.value)
            {
                metadata.original = Some(token.value.clone());
            }
        }
    }
    let keep = !metadata.properties.is_empty()
        || metadata.original.is_some()
        || metadata.pointer_property
        || metadata.json;
    let field = AuthoredField {
        ty: kind.fret_type(),
        value: output,
        alias: resolved.alias.is_some(),
    };
    Ok((field, keep.then_some(metadata)))
}

#[derive(Default)]
struct Scope {
    namespace: String,
    names: BTreeMap<String, usize>,
    exports: BTreeMap<String, usize>,
}

struct Layer {
    uri: AssetUri,
    scope: usize,
    name: String,
    alias: Option<String>,
    theme: Option<Theme>,
    fields: BTreeMap<String, Field>,
    metadata: Option<BlockMetadata>,
}

struct Theme {
    schema: String,
    base: Option<String>,
}

struct Field {
    ty: Option<String>,
    expr: ast::Expr,
}

#[derive(Default)]
pub(super) struct Interchange {
    scopes: Vec<Scope>,
    layers: Vec<Layer>,
    visits: BTreeMap<(AssetUri, String), usize>,
    schema_namespaces: BTreeMap<usize, String>,
}

impl Interchange {
    pub(super) fn new(
        root: &AssetUri,
        modules: &BTreeMap<AssetUri, Module>,
    ) -> Result<Self, Error> {
        let mut graph = Self::default();
        graph.load_scope(root, "", modules)?;
        graph.disambiguate_schemas();
        Ok(graph)
    }

    fn disambiguate_schemas(&mut self) {
        let mut paths = BTreeMap::new();
        let mut overlapping = BTreeSet::new();
        for (id, layer) in self
            .layers
            .iter()
            .enumerate()
            .filter(|(_, layer)| layer.theme.is_none() && !mode_schema(&layer.name))
        {
            let namespace = &self.scopes[layer.scope].namespace;
            for path in layer.fields.keys() {
                if let Some(previous) = paths.insert(qualify(namespace, path), id) {
                    overlapping.extend([id, previous]);
                }
            }
        }
        for id in overlapping {
            let layer = &self.layers[id];
            let namespace = &self.scopes[layer.scope].namespace;
            let alias = layer.alias.as_deref().unwrap_or(&layer.name);
            self.schema_namespaces.insert(id, qualify(namespace, alias));
        }
    }

    fn schema_namespace(&self, id: usize) -> &str {
        self.schema_namespaces
            .get(&id)
            .unwrap_or(&self.scopes[self.layers[id].scope].namespace)
    }

    fn load_scope(
        &mut self,
        uri: &AssetUri,
        namespace: &str,
        modules: &BTreeMap<AssetUri, Module>,
    ) -> Result<usize, Error> {
        let identity = (uri.clone(), namespace.to_owned());
        if let Some(&scope) = self.visits.get(&identity) {
            return Ok(scope);
        }
        if self.scopes.len() >= 256 {
            return Err(invalid(uri.as_str(), "too many imported token namespaces"));
        }
        let scope = self.scopes.len();
        self.visits.insert(identity, scope);
        self.scopes.push(Scope {
            namespace: namespace.to_owned(),
            ..Scope::default()
        });
        let module = modules
            .get(uri)
            .ok_or_else(|| invalid(uri.as_str(), "missing token source module"))?;
        for item in module.syntax.items() {
            let node = item.syntax().clone();
            let exported = item.visibility().is_some();
            if let Some(tokens) = ast::Tokens::cast(node.clone()) {
                let name = required_name(tokens.name())?;
                let id = self.add_layer(&tokens, uri, scope, &name, None)?;
                self.bind(scope, name, id, exported)?;
                if let Some(alias) = tokens.alias() {
                    let alias = name_text(&alias);
                    self.bind(scope, alias.clone(), id, exported)?;
                    self.layers[id].alias = Some(alias);
                }
                continue;
            }
            if let Some(theme) = ast::Theme::cast(node.clone()) {
                let name = required_name(theme.name())?;
                let target = Theme {
                    schema: required_name(theme.schema())?,
                    base: theme.base().as_ref().map(name_text),
                };
                let id = self.add_layer(&theme, uri, scope, &name, Some(target))?;
                self.bind(scope, name, id, exported)?;
                continue;
            }
            let (path, alias, selection) = if let Some(import) = ast::Import::cast(node.clone()) {
                (
                    import.source(),
                    import.namespace_alias(),
                    import.selection(),
                )
            } else if let Some(reexport) = ast::Reexport::cast(node) {
                (reexport.source(), None, reexport.selection())
            } else {
                continue;
            };
            let Some(path) = path.and_then(|p| decode_string_literal(p.text())) else {
                continue;
            };
            let alias = alias.as_ref().map(name_text);
            let imported_namespace = alias
                .as_ref()
                .map_or_else(|| namespace.to_owned(), |alias| join(namespace, alias));
            let target = module.imports.get(&path).ok_or_else(|| {
                invalid(uri.as_str(), format!("unresolved token import `{path}`"))
            })?;
            let imported = self.load_scope(target, &imported_namespace, modules)?;
            if let Some(alias) = alias {
                let exports = self.scopes[imported].exports.clone();
                let schemas: BTreeSet<_> = exports
                    .values()
                    .filter(|&&id| self.layers[id].theme.is_none())
                    .copied()
                    .collect();
                for (name, id) in exports {
                    self.bind(scope, format!("{alias}::{name}"), id, exported)?;
                }
                if schemas.len() == 1
                    && let Some(&id) = schemas.first()
                {
                    self.bind(scope, alias, id, exported)?;
                }
            } else if let Some(selection) = selection {
                for item in selection.items() {
                    let name = required_name(item.name())?;
                    if let Some(&id) = self.scopes[imported].exports.get(&name) {
                        let alias = item.alias().as_ref().map_or(name, name_text);
                        self.bind(scope, alias, id, exported)?;
                    }
                }
            } else {
                for (name, id) in self.scopes[imported].exports.clone() {
                    self.bind(scope, name, id, exported)?;
                }
            }
        }
        Ok(scope)
    }

    fn bind(&mut self, scope: usize, name: String, id: usize, exported: bool) -> Result<(), Error> {
        let scope = &mut self.scopes[scope];
        if let Some(previous) = scope.names.insert(name.clone(), id)
            && previous != id
        {
            return Err(invalid(&name, "duplicate token or theme declaration"));
        }
        if exported {
            scope.exports.insert(name, id);
        }
        Ok(())
    }

    fn add_layer(
        &mut self,
        node: &impl AstNode,
        uri: &AssetUri,
        scope: usize,
        name: &str,
        theme: Option<Theme>,
    ) -> Result<usize, Error> {
        let mut fields = BTreeMap::new();
        read_fields(node.syntax(), "", &mut fields)?;
        let metadata = node
            .doc_comments()
            .iter()
            .find_map(|comment| comment.text().strip_prefix(METADATA).map(str::to_owned));
        let metadata = metadata
            .map(|raw| {
                let raw = decode_string_literal(&raw)
                    .ok_or_else(|| invalid(name, "expected a metadata string"))?;
                BlockMetadata::from_str(&raw)
                    .map_err(|error| invalid(name, format!("invalid metadata JSON: {error}")))
            })
            .transpose()?;
        let id = self.layers.len();
        self.layers.push(Layer {
            uri: uri.clone(),
            scope,
            name: name.to_owned(),
            alias: None,
            theme,
            fields,
            metadata,
        });
        Ok(id)
    }

    pub(super) fn has_base(&self) -> bool {
        self.layers
            .iter()
            .any(|layer| layer.theme.is_none() && !mode_schema(&layer.name))
    }

    fn visible(&self) -> BTreeSet<usize> {
        self.scopes[0].names.values().copied().collect()
    }

    pub(super) fn has_visible_base(&self) -> bool {
        self.visible().iter().any(|&id| {
            let layer = &self.layers[id];
            layer.theme.is_none() && !mode_schema(&layer.name)
        })
    }

    pub(super) fn visible_themes(&self) -> impl Iterator<Item = (String, usize)> + '_ {
        let mut names = BTreeMap::new();
        for (binding, &id) in &self.scopes[0].names {
            let layer = &self.layers[id];
            if layer.theme.is_some() {
                let name = self.theme_name(layer);
                let binding = if binding.rsplit("::").next() == Some(layer.name.as_str()) {
                    name
                } else {
                    binding.clone()
                };
                names.entry(id).or_insert(binding);
            }
        }
        names.into_iter().map(|(id, name)| (name, id))
    }

    fn theme_name(&self, layer: &Layer) -> String {
        let local = layer
            .name
            .strip_prefix(ESCAPED_THEME)
            .and_then(decode_segment)
            .filter(|name| theme_name(name) == layer.name)
            .unwrap_or_else(|| layer.name.clone());
        let scope = &self.scopes[layer.scope].namespace;
        if scope.is_empty() {
            local
        } else {
            format!("{}::{local}", scope.replace('.', "::"))
        }
    }

    fn theme_chain(&self, name: &str) -> Result<(usize, Vec<usize>), Error> {
        if let Some(&id) = self.scopes[0].names.get(name)
            && self.layers[id].theme.is_some()
        {
            return self.theme_chain_from(id, name);
        }
        let mut matches = self
            .layers
            .iter()
            .enumerate()
            .filter(|(_, layer)| layer.theme.is_some() && self.theme_name(layer) == name);
        let (id, _) = matches
            .next()
            .ok_or_else(|| invalid("", format!("unknown theme {name:?}")))?;
        if matches.next().is_some() {
            return Err(invalid(name, "ambiguous theme name"));
        }
        self.theme_chain_from(id, name)
    }

    fn theme_chain_from(&self, mut id: usize, name: &str) -> Result<(usize, Vec<usize>), Error> {
        let schema_of = |layer: &Layer, theme: &Theme| {
            self.scopes[layer.scope]
                .names
                .get(&theme.schema)
                .copied()
                .filter(|&id| self.layers[id].theme.is_none())
                .ok_or_else(|| invalid(name, format!("unknown token schema {:?}", theme.schema)))
        };
        let mut schema = None;
        let mut chain = Vec::new();
        while let Some(theme) = &self.layers[id].theme {
            if chain.contains(&id) {
                return Err(invalid(name, "circular theme inheritance"));
            }
            chain.push(id);
            let layer = &self.layers[id];
            let target = schema_of(layer, theme)?;
            if schema
                .replace(target)
                .is_some_and(|previous| previous != target)
            {
                return Err(invalid(
                    name,
                    "a theme must extend a theme for the same schema",
                ));
            }
            let Some(base) = &theme.base else {
                chain.reverse();
                return Ok((target, chain));
            };
            id = *self.scopes[layer.scope]
                .names
                .get(base)
                .ok_or_else(|| invalid(name, format!("unknown base theme {base:?}")))?;
        }
        Err(invalid(name, "expected a base theme"))
    }

    pub(super) fn color_layers(
        &self,
        modules: &BTreeMap<AssetUri, Module>,
    ) -> Result<Vec<ColorLayer>, Error> {
        let probe = self.probe(modules);
        let mut layers = Vec::new();
        let mut schemas = self.visible();
        schemas.retain(|&id| self.layers[id].theme.is_none());
        let mut themes = Vec::new();
        for (name, id) in self.visible_themes() {
            let (schema, chain) = self.theme_chain_from(id, &name)?;
            schemas.insert(schema);
            let high_contrast = self.layers[id].name.ends_with("high_contrast");
            let name = if high_contrast {
                name.replace("high_contrast", "high-contrast")
            } else {
                name
            };
            themes.push(self.color_layer(schema, &chain, name, high_contrast, &probe));
        }
        for id in schemas {
            layers.push(self.color_layer(id, &[], "base".to_owned(), false, &probe));
        }
        layers.extend(themes);
        Ok(layers)
    }

    fn color_layer(
        &self,
        schema: usize,
        chain: &[usize],
        theme: String,
        high_contrast: bool,
        probe: &impl Fn(usize, &str, Option<usize>) -> Option<Color>,
    ) -> ColorLayer {
        let base = &self.layers[schema];
        let scope = &self.scopes[base.scope].namespace;
        let namespace = scope.replace('.', "::");
        let mut slots = BTreeMap::new();
        for (path, field) in &base.fields {
            if field.ty.as_deref() != Some("Color") {
                continue;
            }
            let (layer, expr) = self.effective_expr(schema, path, chain);
            let range = expr.syntax().range();
            let mut root = expr.syntax();
            while let Some(parent) = root.parent() {
                root = parent;
            }
            let (line, column) = position(root.text(), range.start);
            let color = self.resolve_color(schema, path, schema, chain, probe, 0);
            slots.insert(
                path.clone(),
                ColorSlot {
                    uri: layer.uri.clone(),
                    start: range.start,
                    end: range.end,
                    line,
                    column,
                    color,
                },
            );
        }
        ColorLayer {
            theme,
            high_contrast,
            namespace,
            slots,
        }
    }

    fn effective_expr(&self, schema: usize, path: &str, chain: &[usize]) -> (&Layer, &ast::Expr) {
        chain
            .iter()
            .rev()
            .map(|&id| &self.layers[id])
            .find_map(|layer| Some((layer, &layer.fields.get(path)?.expr)))
            .unwrap_or_else(|| {
                let base = &self.layers[schema];
                (base, &base.fields[path].expr)
            })
    }

    fn resolve_color(
        &self,
        schema: usize,
        path: &str,
        themed_schema: usize,
        chain: &[usize],
        probe: &impl Fn(usize, &str, Option<usize>) -> Option<Color>,
        depth: usize,
    ) -> Option<Color> {
        if depth >= MAX_REFERENCE_DEPTH {
            return None;
        }
        let chain_for_slot = if schema == themed_schema { chain } else { &[] };
        let (layer, expr) = self.effective_expr(schema, path, chain_for_slot);
        match expr {
            ast::Expr::Token(query) => {
                let (target, path) = self.reference_target(layer.scope, path, query).ok()?;
                self.resolve_color(target, &path, themed_schema, chain, probe, depth + 1)
            }
            _ => Color::from_hex(expr.syntax().text().trim())
                .or_else(|| probe(schema, path, chain_for_slot.last().copied())),
        }
    }

    fn probe<'a>(
        &'a self,
        modules: &'a BTreeMap<AssetUri, Module>,
    ) -> impl Fn(usize, &str, Option<usize>) -> Option<Color> + 'a {
        let cache = RefCell::new(BTreeMap::new());
        move |schema, path, theme| {
            let base = &self.layers[schema];
            let key = (schema, path.to_owned(), theme);
            *cache.borrow_mut().entry(key).or_insert_with(|| {
                let (uri, name, theme) = if let Some(layer) = theme.map(|id| &self.layers[id]) {
                    (
                        &layer.uri,
                        layer.theme.as_ref()?.schema.as_str(),
                        Some(layer.name.as_str()),
                    )
                } else {
                    (&base.uri, base.name.as_str(), None)
                };
                let query = path.split('.').fold(format!("${name}"), |mut query, part| {
                    if is_value_name(part) {
                        write!(query, ".{part}").ok();
                    } else {
                        query.push('[');
                        quote(&mut query, part);
                        query.push(']');
                    }
                    query
                });
                color_probe(modules, uri, &query, theme)
            })
        }
    }

    pub(super) fn read(
        &self,
        theme: Option<&str>,
        modules: &BTreeMap<AssetUri, Module>,
    ) -> Result<Document, Error> {
        let (selected, themes) = match theme {
            Some(name) => {
                let (selected, themes) = self.theme_chain(name)?;
                (Some(selected), themes)
            }
            None if !self.has_base() => {
                return Err(invalid("", "expected a token schema or a selected theme"));
            }
            None => (None, Vec::new()),
        };
        self.read_layers(None, selected, &themes, modules)
    }

    pub(super) fn read_visible(
        &self,
        theme: Option<usize>,
        modules: &BTreeMap<AssetUri, Module>,
    ) -> Result<Document, Error> {
        let (selected, themes) = match theme {
            Some(id) => {
                let (schema, chain) = self.theme_chain_from(id, &self.layers[id].name)?;
                (Some(schema), chain)
            }
            None => (None, Vec::new()),
        };
        self.read_layers(Some(&self.visible()), selected, &themes, modules)
    }

    fn read_layers(
        &self,
        visible: Option<&BTreeSet<usize>>,
        selected: Option<usize>,
        themes: &[usize],
        modules: &BTreeMap<AssetUri, Module>,
    ) -> Result<Document, Error> {
        let mut document = Document::default();
        let mut active = BTreeMap::new();
        let mode_scope = selected
            .map(|id| &self.layers[id])
            .filter(|layer| mode_schema(&layer.name))
            .map(|layer| layer.scope);
        for (id, layer) in self.layers.iter().enumerate() {
            if layer.theme.is_none()
                && (Some(id) == selected || visible.is_none_or(|visible| visible.contains(&id)))
                && (!mode_schema(&layer.name) || Some(id) == selected)
                && !(layer.name == SCHEMA && Some(layer.scope) == mode_scope)
            {
                self.apply_layer(&mut document, &mut active, id, id)?;
            }
        }
        if let Some(schema) = selected {
            for &id in themes {
                self.apply_layer(&mut document, &mut active, schema, id)?;
            }
        }
        let probe = self.probe(modules);
        for (path, (schema, layer, local)) in &active {
            let theme = themes.last().copied().filter(|_| selected == Some(*schema));
            let color = || probe(*schema, local, theme);
            let token = self.read_token(&document, path, *schema, *layer, local, color)?;
            document.tokens.insert(path.clone(), token);
        }
        Ok(document)
    }

    fn apply_layer<'a>(
        &'a self,
        document: &mut Document,
        active: &mut BTreeMap<String, (usize, usize, &'a str)>,
        schema: usize,
        id: usize,
    ) -> Result<(), Error> {
        let scope = self.schema_namespace(schema);
        let layer = &self.layers[id];
        if let Some(metadata) = &layer.metadata {
            for (path, properties) in &metadata.groups {
                validate_path(path, true)?;
                document
                    .groups
                    .entry(qualify(scope, path))
                    .or_default()
                    .extend(properties.clone());
            }
        }
        for path in layer.fields.keys() {
            if !self.layers[schema].fields.contains_key(path) {
                return Err(invalid(path, "theme overrides an undeclared slot"));
            }
            let qualified = qualify(scope, path);
            if active
                .insert(qualified.clone(), (schema, id, path))
                .is_some_and(|(prior, _, _)| prior != schema)
            {
                return Err(invalid(
                    &qualified,
                    "token schemas have overlapping DTCG paths",
                ));
            }
        }
        Ok(())
    }

    fn read_token(
        &self,
        document: &Document,
        path: &str,
        schema: usize,
        id: usize,
        local: &str,
        color: impl FnOnce() -> Option<Color>,
    ) -> Result<Token, Error> {
        let base = &self.layers[schema];
        let layer = &self.layers[id];
        let field = &layer.fields[local];
        let scope = self.schema_namespace(schema);
        let ty = base.fields[local].ty.as_deref().unwrap_or_default();
        let metadata = layer.metadata.as_ref().or(base.metadata.as_ref());
        let empty = TokenMetadata::default();
        let token_metadata = metadata
            .and_then(|block| block.tokens.get(local))
            .unwrap_or(&empty);
        let mut properties = token_metadata.properties.clone();
        let original = token_metadata.original.as_ref();
        let preview = token_metadata.preview.as_ref();
        let value = if let ast::Expr::Token(query) = &field.expr {
            let target = self.read_reference(layer.scope, path, query)?;
            if let Some(original) = original
                && let Some(Reference::Pointer(pointer)) = Reference::read(original, path)?
                && let Some(previous) = pointer.token_path()
            {
                if scope.is_empty() && previous == target {
                    original.clone()
                } else {
                    pointer.retarget(&target).as_value()
                }
            } else {
                Value::from(format!("{{{target}}}"))
            }
        } else {
            let inherited = metadata
                .map(|block| super::inherited_kind(&block.groups, local))
                .transpose()?
                .flatten();
            let expected = Kind::declared(&properties, path)?
                .or(inherited.filter(|kind| kind.fret_type() == ty));
            let (kind, mut value) = if token_metadata.json {
                let kind =
                    expected.ok_or_else(|| invalid(path, "a JSON token requires a DTCG type"))?;
                let raw = literal_string(&field.expr)
                    .ok_or_else(|| invalid(path, "expected a quoted JSON payload"))?;
                (
                    kind,
                    json::from_str(&raw)
                        .map_err(|error| invalid(path, format!("invalid token JSON: {error}")))?,
                )
            } else {
                read_literal(ty, &field.expr, expected, original, preview, path, color)?
            };
            if kind == Kind::Dimension {
                set_logical_pixels(
                    &mut properties,
                    field.expr.syntax().text().trim().ends_with("dp"),
                    path,
                )?;
            }
            if expected.is_none()
                || document.inherited_kind(path)? != Some(kind) && !properties.contains_key("$type")
            {
                properties.insert("$type".into(), Value::from(kind.as_str()));
            }
            if let Some(original) = original {
                if let Some(preview) = preview
                    && matches!(
                        Reference::read(original, path)?,
                        Some(Reference::Pointer(_))
                    )
                    && (value == *original
                        || value::project(kind, &value, path)?
                            == value::project(kind, preview, path)?)
                {
                    value = original.clone();
                } else if value::uses_exponent(kind, original)
                    && value::project(kind, original, path)?.literal()
                        == Some(field.expr.syntax().text().trim().to_owned())
                {
                    value = original.clone();
                }
            }
            if !scope.is_empty() {
                qualify_references(&mut value, &scope.replace('.', "::"), path)?;
            }
            value
        };
        let pointer_property = token_metadata.pointer_property && value.get("$ref").is_some();
        Ok(Token {
            properties,
            value,
            pointer_property,
        })
    }

    fn read_reference(
        &self,
        scope: usize,
        path: &str,
        query: &ast::Query,
    ) -> Result<String, Error> {
        let (id, tail) = self.reference_target(scope, path, query)?;
        Ok(qualify(self.schema_namespace(id), &tail))
    }

    fn reference_target(
        &self,
        scope: usize,
        path: &str,
        query: &ast::Query,
    ) -> Result<(usize, String), Error> {
        let target = query
            .path()
            .ok_or_else(|| invalid(path, "expected a token path"))?;
        let head = target
            .head()
            .map(|part| part.text().to_owned())
            .collect::<Vec<_>>()
            .join("::");
        if matches!(head.as_str(), "env" | "view") {
            return Err(invalid(path, "expected a local .fret token path"));
        }
        let unknown = || invalid(path, format!("unknown token {}", query.syntax().text()));
        let id = *self.scopes[scope].names.get(&head).ok_or_else(unknown)?;
        let layer = &self.layers[id];
        let tail = target
            .segments()
            .map(|segment| {
                match segment {
                    ast::TokenSegment::Field(key) => {
                        key.identifier().map(|token| token.text().to_owned())
                    }
                    ast::TokenSegment::StringIndex(token) => decode_string_literal(token.text()),
                }
                .ok_or_else(|| invalid(path, "invalid token query segment"))
            })
            .collect::<Result<Vec<_>, _>>()?
            .join(".");
        if layer.theme.is_some() || !layer.fields.contains_key(&tail) {
            return Err(unknown());
        }
        Ok((id, tail))
    }
}

fn read_fields(
    node: &SyntaxNode,
    prefix: &str,
    fields: &mut BTreeMap<String, Field>,
) -> Result<(), Error> {
    let mut keys = BTreeSet::new();
    for child in node.children() {
        let (key, value, ty) = match child.kind() {
            SyntaxKind::TokenField => {
                let field = ast::TokenField::cast(child.clone())
                    .ok_or_else(|| invalid(prefix, "expected a token field"))?;
                (field.key(), field.value(), field.type_expr())
            }
            SyntaxKind::ThemeField => {
                let field = ast::ThemeField::cast(child.clone())
                    .ok_or_else(|| invalid(prefix, "expected a theme field"))?;
                (field.key(), field.value(), None)
            }
            SyntaxKind::TokenGroup => (
                ast::TokenGroup::cast(child.clone()).and_then(|group| group.key()),
                None,
                None,
            ),
            SyntaxKind::ThemeGroup => (
                ast::ThemeGroup::cast(child.clone()).and_then(|group| group.key()),
                None,
                None,
            ),
            _ => continue,
        };
        let key = key
            .and_then(|key| key.spelling())
            .and_then(|token| {
                if token.kind() == SyntaxKind::Ident {
                    Some(token.text().to_owned())
                } else {
                    decode_string_literal(token.text())
                }
            })
            .ok_or_else(|| invalid(prefix, "expected a token key"))?;
        let path = join(prefix, &key);
        super::validate_name(&key, &path)?;
        if !keys.insert(key) {
            return Err(invalid(&path, "duplicate token or group key"));
        }
        if let Some(expr) = value {
            let ty = ty.map(|ty| ty.syntax().text().trim().to_owned());
            fields.insert(path, Field { ty, expr });
        } else {
            read_fields(&child, &path, fields)?;
        }
    }
    Ok(())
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

fn literal_string(expr: &ast::Expr) -> Option<String> {
    let ast::Expr::Literal(literal) = expr else {
        return None;
    };
    decode_string_literal(literal.value()?.text())
}

fn read_literal(
    ty: &str,
    expr: &ast::Expr,
    expected: Option<Kind>,
    original: Option<&Value>,
    preview: Option<&Value>,
    path: &str,
    resolve_color: impl FnOnce() -> Option<Color>,
) -> Result<(Kind, Value), Error> {
    let raw = expr.syntax().text().trim();
    let invalid_value = || invalid(path, "expected a typed literal or a bare token reference");
    let (kind, value) = match ty {
        "Color" => {
            let color = if let Some(color) = Color::from_hex(raw) {
                let [r, g, b, a] = color.to_array().map(f64::from);
                let [r, g, b] =
                    [r, g, b].map(|linear| value::byte_channel(value::linear_to_srgb(linear)));
                let rgba = [r, g, b, value::byte_channel(a)];
                match original {
                    Some(original) => value::edited_color(
                        rgba,
                        value::rgba(preview.unwrap_or(original), path)?,
                        original,
                    ),
                    _ => value::color_json(rgba),
                }
            } else {
                match value::read_color_expression(raw, path) {
                    Ok(Some(color)) => color,
                    literal => match resolve_color() {
                        Some(color) => {
                            let [r, g, b, a] = color.to_array().map(f64::from);
                            let [r, g, b] = [r, g, b].map(value::linear_to_srgb);
                            value::color_json([r, g, b, a].map(value::byte_channel))
                        }
                        None => return Err(literal.err().unwrap_or_else(invalid_value)),
                    },
                }
            };
            (Kind::Color, color)
        }
        "Length" => {
            let logical = raw.strip_suffix("dp").map(|number| format!("{number}px"));
            (
                Kind::Dimension,
                quantity(logical.as_deref().unwrap_or(raw), &["px", "rem"])
                    .ok_or_else(|| invalid(path, "dimension unit must be dp, px or rem"))?,
            )
        }
        "Duration" => (
            Kind::Duration,
            quantity(raw, &["ms", "s"])
                .ok_or_else(|| invalid(path, "duration unit must be ms or s"))?,
        ),
        "Int" | "u64" | "Number" | "Ratio" | "RatioScale" => {
            let raw = match ty {
                "RatioScale" => raw.strip_suffix('x').ok_or_else(invalid_value)?,
                "u64" => raw.strip_suffix("u64").unwrap_or(raw),
                _ => raw,
            };
            let number = read_number(raw).ok_or_else(invalid_value)?;
            if expected == Some(Kind::FontWeight) {
                let value = match original {
                    Some(original) if matches!(value::weight(original, ""), Ok(weight) if weight.as_f64() == number.as_f64()) => {
                        original.clone()
                    }
                    _ => Value::Number(number),
                };
                (Kind::FontWeight, value)
            } else {
                (Kind::Number, Value::Number(number))
            }
        }
        "String" => {
            let text = literal_string(expr).ok_or_else(invalid_value)?;
            match expected {
                Some(Kind::FontFamily) => {
                    let original = preview.or(original);
                    let value = if original.is_some_and(Value::is_string) {
                        Value::from(text)
                    } else {
                        value::read_family(&text, original.is_some_and(Value::is_array), path)?
                    };
                    (Kind::FontFamily, value)
                }
                Some(kind @ (Kind::FontWeight | Kind::StrokeStyle)) => (kind, Value::from(text)),
                _ => (Kind::String, Value::from(text)),
            }
        }
        "SurfaceClip" if matches!(expr, ast::Expr::DotEnum(_)) => (Kind::String, Value::from(raw)),
        "TextStyle" if matches!(expr, ast::Expr::Record(_)) => {
            (Kind::String, Value::from(format!("{ty} {raw}")))
        }
        ty if ty.starts_with("AssetRef<") && ty.ends_with('>') => (
            Kind::String,
            Value::from(literal_string(expr).ok_or_else(invalid_value)?),
        ),
        _ => return Err(invalid_value()),
    };
    if expected.is_some_and(|expected| expected != kind) {
        return Err(invalid(path, "token value does not match its DTCG type"));
    }
    Ok((kind, value))
}

fn logical_pixels(properties: &Object) -> bool {
    properties
        .get("$extensions")
        .and_then(|value| value.get("fret"))
        .and_then(|value| value.get("unit"))
        .and_then(Value::as_str)
        == Some("dp")
}

fn set_logical_pixels(properties: &mut Object, dp: bool, path: &str) -> Result<(), Error> {
    if !dp && !logical_pixels(properties) {
        return Ok(());
    }
    let extensions = properties
        .entry("$extensions".into())
        .or_insert_with(|| Value::Object(Object::new()))
        .as_object_mut()
        .ok_or_else(|| invalid(path, "expected a token extension object"))?;
    let fret = extensions
        .entry("fret".into())
        .or_insert_with(|| Value::Object(Object::new()))
        .as_object_mut()
        .ok_or_else(|| invalid(path, "expected a Fret extension object"))?;
    if dp {
        fret.insert("unit".into(), Value::from("dp"));
    } else {
        fret.remove("unit");
        if fret.is_empty() {
            extensions.remove("fret");
        }
        if extensions.is_empty() {
            properties.remove("$extensions");
        }
    }
    Ok(())
}

fn read_number(raw: &str) -> Option<Number> {
    let text = raw.replace('_', "");
    text.parse::<Number>()
        .ok()
        .or_else(|| text.parse::<f64>().ok().and_then(Number::from_f64))
}

fn quantity(raw: &str, units: &[&str]) -> Option<Value> {
    let (number, unit) = if raw == "0" {
        (raw, *units.first()?)
    } else {
        units
            .iter()
            .find_map(|unit| raw.strip_suffix(unit).map(|number| (number, *unit)))?
    };
    Some(json::obj([
        ("value", Value::Number(read_number(number)?)),
        ("unit", Value::from(unit)),
    ]))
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
                || matches!(ch, '\u{061c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}' | '\u{2066}'..='\u{2069}' | '\u{feff}') =>
            {
                write!(output, "\\u{{{:x}}}", u32::from(ch)).ok();
            }
            ch => output.push(ch),
        }
    }
    output.push('"');
}

fn required_name(name: Option<ast::Name>) -> Result<String, Error> {
    name.as_ref()
        .map(name_text)
        .ok_or_else(|| invalid("", "expected a declaration name"))
}

fn name_text(name: &ast::Name) -> String {
    name.segments()
        .map(|token| token.text().to_owned())
        .collect::<Vec<_>>()
        .join("::")
}

fn theme_name(name: &str) -> String {
    if !name.starts_with('_')
        && !name.starts_with(ESCAPED_THEME)
        && is_value_name(name)
        && !matches!(
            name,
            "let"
                | "if"
                | "else"
                | "match"
                | "for"
                | "in"
                | "when"
                | "as"
                | "part"
                | "export"
                | "override"
                | "slot"
                | "fill"
                | "on"
                | "set"
                | "emit"
                | "provide"
                | "consume"
                | "command_context"
        )
    {
        name.to_owned()
    } else {
        encode_name(ESCAPED_THEME, name)
    }
}

fn encode_name(prefix: &str, name: &str) -> String {
    let mut encoded = prefix.to_owned();
    for byte in name.bytes() {
        write!(encoded, "{byte:02x}").ok();
    }
    encoded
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

fn mode_schema(name: &str) -> bool {
    name.strip_prefix(MODE_SCHEMA)
        .and_then(decode_segment)
        .is_some()
}

fn qualify(scope: &str, path: &str) -> String {
    if path.is_empty() {
        scope.to_owned()
    } else {
        join(scope, path)
    }
}
