//! Strict KDL v2 parsing and source provenance for declarative `.fret` assets.

use std::{borrow::Cow, sync::Arc};

use fret_core::layout::{Length, SafeEdge};
use fret_render::Color;
use kdl::{KdlDocument, KdlEntry, KdlIdentifier, KdlNode, KdlValue};
use rustc_hash::{FxHashMap, FxHashSet};
use smol_str::{SmolStr, format_smolstr};
use thiserror::Error;

use crate::{
    asset::{AssetDependency, AssetUri},
    expr::CompiledExpr,
    value::{PathInterner, UiValue},
};

/// A byte range in one source document.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct SourceSpan {
    pub file_id: u32,
    pub start: usize,
    pub len: usize,
}

impl SourceSpan {
    pub(crate) fn new(file_id: u32, start: usize, len: usize) -> Self {
        Self {
            file_id,
            start,
            len,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum PropExpr {
    Literal(UiValue),
    Binding(SmolStr),
    Token(SmolStr),
    Localize(SmolStr),
    Asset(AssetUri),
}

#[derive(Debug, Clone, PartialEq)]
pub struct BlueprintEntry {
    pub name: Option<SmolStr>,
    pub value: PropExpr,
    pub annotation: Option<SmolStr>,
    pub span: SourceSpan,
}

impl BlueprintEntry {
    pub fn as_str(&self) -> Option<&str> {
        match &self.value {
            PropExpr::Literal(UiValue::Str(text)) => Some(text),
            PropExpr::Asset(uri) => Some(uri.as_str()),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct BlueprintNode {
    pub tag: SmolStr,
    pub entries: Arc<[BlueprintEntry]>,
    pub children: Vec<BlueprintNode>,
    pub span: SourceSpan,
}

impl BlueprintNode {
    pub fn prop(&self, name: &str) -> Option<&BlueprintEntry> {
        self.entries
            .iter()
            .rfind(|entry| entry.name.as_deref() == Some(name))
    }

    pub fn arg(&self, index: usize) -> Option<&BlueprintEntry> {
        self.entries
            .iter()
            .filter(|entry| entry.name.is_none())
            .nth(index)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct StyleRule {
    pub selector: SmolStr,
    pub entries: Arc<[BlueprintEntry]>,
    pub properties: Vec<BlueprintNode>,
    pub span: SourceSpan,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TemplateDef {
    pub name: SmolStr,
    pub entries: Arc<[BlueprintEntry]>,
    pub roots: Vec<BlueprintNode>,
    pub span: SourceSpan,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BlueprintImport {
    pub uri: AssetUri,
    pub alias: Option<SmolStr>,
    pub entries: Arc<[BlueprintEntry]>,
    pub span: SourceSpan,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct UiBlueprint {
    pub styles: Vec<StyleRule>,
    pub templates: Vec<TemplateDef>,
    pub tokens: Vec<BlueprintNode>,
    pub themes: Vec<BlueprintNode>,
    pub states: Vec<BlueprintNode>,
    pub computed: Vec<BlueprintNode>,
    pub keyframes: Vec<BlueprintNode>,
    pub externs: Vec<BlueprintNode>,
    pub actions: Vec<BlueprintNode>,
    pub imports: Vec<BlueprintImport>,
    pub dependencies: Vec<AssetDependency>,
}

impl UiBlueprint {
    fn dependency(&self, file_id: u32) -> Option<&AssetDependency> {
        self.dependencies
            .get(file_id as usize)
            .filter(|source| source.file_id == file_id)
    }

    pub(crate) fn asset_uri(&self, file: u32, uri: &AssetUri) -> AssetUri {
        self.dependency(file)
            .map_or_else(|| uri.clone(), |source| source.uri.resolve(uri))
    }

    pub fn namespace(&self, file_id: u32) -> &str {
        self.dependency(file_id)
            .map_or("", |source| source.namespace.as_str())
    }

    /// Qualifies a declaration or a reference in its source namespace.
    pub fn canonical_name<'a>(&self, file_id: u32, name: &'a str) -> Cow<'a, str> {
        let namespace = self.namespace(file_id);
        if namespace.is_empty() {
            Cow::Borrowed(name)
        } else {
            Cow::Owned(format!("{namespace}::{name}"))
        }
    }

    /// Resolves a source token reference to its canonical `DataStore` path.
    pub fn canonical_token<'a>(&self, file_id: u32, token: &'a str) -> Cow<'a, str> {
        let namespace = self.namespace(file_id);
        if !namespace.is_empty()
            && !token.starts_with("$env.")
            && !token.starts_with("$locale.")
            && let Some(name) = token.strip_prefix('$')
        {
            return Cow::Owned(format!("${namespace}::{name}"));
        }
        Cow::Borrowed(token)
    }

    pub(crate) fn append(&mut self, mut source: Self, namespace: &str) {
        for template in &mut source.templates {
            if !namespace.is_empty() {
                template.name = format_smolstr!("{namespace}::{}", template.name);
            }
        }
        self.styles.append(&mut source.styles);
        self.templates.append(&mut source.templates);
        self.tokens.append(&mut source.tokens);
        self.themes.append(&mut source.themes);
        self.states.append(&mut source.states);
        self.computed.append(&mut source.computed);
        self.keyframes.append(&mut source.keyframes);
        self.externs.append(&mut source.externs);
        self.actions.append(&mut source.actions);
        self.imports.append(&mut source.imports);
    }
}

#[derive(Debug, Error)]
pub enum BlueprintError {
    #[error("{message} ({span:?})")]
    Invalid { span: SourceSpan, message: String },
}

impl BlueprintError {
    pub(crate) fn invalid(span: SourceSpan, message: impl Into<String>) -> Self {
        let message = message.into();
        Self::Invalid { span, message }
    }

    pub fn span(&self) -> SourceSpan {
        let Self::Invalid { span, .. } = self;
        *span
    }

    pub fn message(&self) -> &str {
        let Self::Invalid { message, .. } = self;
        message
    }
}

type Parsed<T> = Result<T, BlueprintError>;

pub fn parse_blueprint(source: &str) -> Parsed<UiBlueprint> {
    parse_blueprint_with_file_id(source, 0)
}

pub fn parse_blueprint_with_file_id(source: &str, file_id: u32) -> Parsed<UiBlueprint> {
    let doc = KdlDocument::parse_v2(source).map_err(|error| {
        if let Some(diagnostic) = error.diagnostics.first() {
            let span = SourceSpan::new(file_id, diagnostic.span.offset(), diagnostic.span.len());
            let message = diagnostic
                .message
                .as_deref()
                .or(diagnostic.label.as_deref());
            BlueprintError::invalid(span, message.unwrap_or("invalid KDL v2 syntax"))
        } else {
            BlueprintError::invalid(SourceSpan::new(file_id, 0, source.len()), error.to_string())
        }
    })?;
    let mut blueprint = UiBlueprint::default();
    for kdl in doc.nodes() {
        let node = parse_node(kdl, file_id, Scope::File)?;
        let tag = node.tag.as_str();
        match tag {
            "style" | "template" => {
                let name = require_text(node.arg(0), node.span, "expected a name")?.into();
                let span = node.span;
                if tag == "style" {
                    blueprint.styles.push(StyleRule {
                        selector: name,
                        entries: node.entries,
                        properties: node.children,
                        span,
                    });
                } else {
                    blueprint.templates.push(TemplateDef {
                        name,
                        entries: node.entries,
                        roots: node.children,
                        span,
                    });
                }
            }
            "import" => blueprint.imports.push(parse_import(node)?),
            "tokens" => blueprint.tokens.push(node),
            "theme" => blueprint.themes.push(node),
            "state" => blueprint.states.push(node),
            "computed" => blueprint.computed.push(node),
            "keyframes" => blueprint.keyframes.push(node),
            "extern" => blueprint.externs.push(node),
            "action" => blueprint.actions.push(node),
            _ => {
                return Err(BlueprintError::invalid(
                    node.span,
                    format!("unknown top-level declaration `{tag}`"),
                ));
            }
        }
    }
    Ok(blueprint)
}

fn parse_import(node: BlueprintNode) -> Parsed<BlueprintImport> {
    let entry = node.arg(0);
    let text = require_text(entry, node.span, "expected an import URI")?;
    let uri = AssetUri::new(text).map_err(|e| entry_error(&node, entry, &e.to_string()))?;
    let alias = node
        .prop("as")
        .map(|entry| {
            entry
                .as_str()
                .filter(|text| namespace_segment(text))
                .map(SmolStr::new)
                .ok_or_else(|| BlueprintError::invalid(entry.span, "invalid import alias"))
        })
        .transpose()?;
    let span = node.span;
    Ok(BlueprintImport {
        uri,
        alias,
        entries: node.entries,
        span,
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Scope {
    File,
    Theme,
    Template,
    Values,
}

fn parse_node(kdl: &KdlNode, file_id: u32, scope: Scope) -> Parsed<BlueprintNode> {
    let tag = kdl.name().value();
    let span = SourceSpan::new(file_id, kdl.span().offset(), kdl.span().len());
    let mut position = 0;
    let mut entries = Vec::with_capacity(kdl.entries().len());
    for entry in kdl.entries() {
        let arg = entry.name().is_none().then_some(position);
        position += usize::from(arg.is_some());
        entries.push(parse_entry(entry, file_id, scope, tag, arg)?);
    }
    let child_scope = match (scope, tag) {
        (Scope::File, "theme") => Scope::Theme,
        (Scope::File, "template") | (Scope::Template, _) => Scope::Template,
        _ => Scope::Values,
    };
    let children = kdl
        .children()
        .iter()
        .flat_map(|document| document.nodes())
        .map(|child| parse_node(child, file_id, child_scope))
        .collect::<Result<Vec<_>, _>>()?;
    let node = BlueprintNode {
        tag: SmolStr::new(tag),
        entries: entries.into(),
        children,
        span,
    };
    validate_node(&node, scope, kdl.children().is_some())?;
    if tag == "tokens"
        && matches!(scope, Scope::File | Scope::Theme)
        && let Some(token) = node.children.iter().find(|token| token.arg(0).is_none())
    {
        return Err(entry_error(token, None, "requires a token value"));
    }
    Ok(node)
}

fn validate_node(node: &BlueprintNode, scope: Scope, block: bool) -> Parsed<()> {
    let tag = node.tag.as_str();
    for index in 0..names(scope, tag) {
        require_text(
            node.arg(index),
            node.span,
            "expected a declaration name or kind",
        )?;
    }
    let block_tags: &[&str] = match scope {
        Scope::File => &["style", "template", "tokens", "theme", "keyframes"],
        Scope::Theme => &["style", "tokens"],
        Scope::Template => &["if", "for"],
        Scope::Values => &[],
    };
    if !block && block_tags.contains(&tag) {
        return Err(entry_error(node, None, "requires a child block"));
    }
    if scope == Scope::Template
        && let Some(entry) = node.prop("commit")
        && !matches!(entry.as_str(), Some("change" | "blur" | "enter"))
    {
        return Err(BlueprintError::invalid(
            entry.span,
            "expected change, blur, or enter",
        ));
    }
    if tag == "extern"
        && scope == Scope::File
        && let Some(entry) = node.prop("read-only")
        && !matches!(entry.value, PropExpr::Literal(UiValue::Bool(_)))
    {
        return Err(BlueprintError::invalid(entry.span, "expected a boolean"));
    }
    let input = match (scope, tag) {
        (Scope::File, "state") if node.arg(1).is_none() => {
            return Err(entry_error(node, None, "requires an initial value"));
        }
        (Scope::File, "computed") => node.arg(1),
        (Scope::Template, "if") => node.arg(0),
        (Scope::Template, "for") => {
            for field in ["item", "key"] {
                require_text(
                    node.prop(field),
                    node.span,
                    "`for` requires an `item` and a `key`",
                )?;
            }
            node.prop("in")
        }
        _ => return Ok(()),
    };
    if input.is_none_or(|entry| matches!(entry.value, PropExpr::Literal(_))) {
        return Err(entry_error(node, input, "requires an expression"));
    }
    Ok(())
}

fn names(scope: Scope, tag: &str) -> usize {
    match (scope, tag) {
        (Scope::File, "extern") => 2,
        (
            Scope::File,
            "style" | "template" | "import" | "theme" | "state" | "computed" | "keyframes"
            | "action",
        )
        | (Scope::Theme, "style")
        | (Scope::Template, "use" | "slot") => 1,
        _ => 0,
    }
}

fn require_text<'a>(
    entry: Option<&'a BlueprintEntry>,
    span: SourceSpan,
    what: &str,
) -> Parsed<&'a str> {
    entry
        .and_then(BlueprintEntry::as_str)
        .filter(|text| !text.trim().is_empty())
        .ok_or_else(|| BlueprintError::invalid(entry.map_or(span, |entry| entry.span), what))
}

fn entry_error(node: &BlueprintNode, entry: Option<&BlueprintEntry>, what: &str) -> BlueprintError {
    let span = entry.map_or(node.span, |entry| entry.span);
    BlueprintError::invalid(span, format!("`{}` {what}", node.tag))
}

fn parse_entry(
    entry: &KdlEntry,
    file_id: u32,
    scope: Scope,
    tag: &str,
    arg: Option<usize>,
) -> Parsed<BlueprintEntry> {
    let span = SourceSpan::new(file_id, entry.span().offset(), entry.span().len());
    let name = entry.name().map(KdlIdentifier::value);
    let annotation = entry.ty().map(KdlIdentifier::value);
    let name_arg = arg.is_some_and(|position| position < names(scope, tag))
        || (scope == Scope::File && tag == "import" && name == Some("as"));
    let expression = matches!(
        (scope, tag, arg),
        (Scope::File, "computed", Some(1)) | (Scope::Template, "if", Some(0))
    ) || (scope == Scope::Template && tag == "for" && name == Some("in"))
        || name.is_some_and(|key| key.starts_with("bind:"));
    let field = name.unwrap_or(tag);
    let plain = field.starts_with("on-")
        || matches!(
            field,
            "class" | "id" | "item" | "key" | "commit" | "fallback"
        );
    let literal = |value| Ok(PropExpr::Literal(value));
    let invalid = |message| BlueprintError::invalid(span, message);
    let raw = entry.value();
    let value = match (annotation, raw) {
        (Some("t"), KdlValue::String(text)) if !text.trim().is_empty() => {
            Ok(PropExpr::Localize(text.as_str().into()))
        }
        (Some("t"), _) => Err(invalid("expected a translation key")),
        (Some(unit), _) if UNITS.contains(&unit) || unit == "pct" => {
            let unit = if unit == "pct" { "%" } else { unit };
            let number = raw
                .as_float()
                .or_else(|| raw.as_integer().map(|n| n as f64));
            let value = number.and_then(|number| unit_value(unit, number));
            value
                .map(PropExpr::Literal)
                .ok_or_else(|| invalid("invalid unit number"))
        }
        (_, KdlValue::String(text)) if name_arg => literal(UiValue::Str(text.as_str().into())),
        (_, KdlValue::String(text)) => {
            let bare = entry.format().is_some_and(|f| f.value_repr == *text);
            if bare && let Some(token) = text.strip_prefix('$') {
                if !token
                    .split("::")
                    .all(|part| part.split('.').all(namespace_segment))
                {
                    return Err(invalid("invalid token reference"));
                }
                Ok(PropExpr::Token(text.as_str().into()))
            } else if expression || text.contains('{') {
                Ok(PropExpr::Binding(text.as_str().into()))
            } else if is_asset(field) {
                let uri = AssetUri::new(text)
                    .map_err(|error| BlueprintError::invalid(span, error.to_string()))?;
                Ok(PropExpr::Asset(uri))
            } else if !plain && let Some(value) = literal_string(text) {
                value
                    .filter(|_| !bare)
                    .map(PropExpr::Literal)
                    .ok_or_else(|| invalid("expected a quoted hex color or unit"))
            } else {
                literal(UiValue::Str(text.as_str().into()))
            }
        }
        (_, KdlValue::Integer(n)) => i64::try_from(*n)
            .map(|n| PropExpr::Literal(UiValue::I64(n)))
            .map_err(|_| invalid("integer outside i64 range")),
        (_, KdlValue::Float(n)) => literal(UiValue::F64(*n)),
        (_, KdlValue::Bool(value)) => literal(UiValue::Bool(*value)),
        (_, KdlValue::Null) => literal(UiValue::Null),
    }?;
    let annotation = annotation.map(SmolStr::new);
    let name = name.map(SmolStr::new);
    Ok(BlueprintEntry {
        name,
        value,
        annotation,
        span,
    })
}

fn namespace_segment(text: &str) -> bool {
    !text.is_empty()
        && text
            .chars()
            .all(|ch| ch.is_alphanumeric() || matches!(ch, '-' | '_'))
}

const UNITS: &[&str] = &["px", "%", "vw", "vh", "vmin", "vmax", "rem", "ms", "s"];

fn unit_value(unit: &str, value: f64) -> Option<UiValue> {
    if matches!(unit, "ms" | "s") {
        let ms = if unit == "s" { value * 1000.0 } else { value };
        return ms.is_finite().then_some(UiValue::F64(ms));
    }
    let value = (if unit == "%" { value / 100.0 } else { value }) as f32;
    if !value.is_finite() {
        return None;
    }
    let length = match unit {
        "px" => Length::Px(value),
        "%" => Length::Percent(value),
        "vw" => Length::Vw(value),
        "vh" => Length::Vh(value),
        "vmin" => Length::Vmin(value),
        "vmax" => Length::Vmax(value),
        "rem" => Length::Rem(value),
        _ => return None,
    };
    Some(UiValue::Length(length))
}

fn literal_string(text: &str) -> Option<Option<UiValue>> {
    if let Some(hex) = text.strip_prefix('#') {
        return Some(hex_color(hex).map(UiValue::Color));
    }
    if let Some(safe) = text.strip_prefix("safe-") {
        let split = safe.find(['+', '-']).unwrap_or(safe.len());
        let (side, offset) = safe.split_at(split);
        let edge = match side {
            "top" => SafeEdge::Top,
            "right" => SafeEdge::Right,
            "bottom" => SafeEdge::Bottom,
            "left" => SafeEdge::Left,
            _ => return None,
        };
        let offset = if offset.is_empty() {
            Some(0.0)
        } else {
            offset.parse::<f32>().ok()
        };
        return Some(
            offset
                .filter(|n| n.is_finite())
                .map(|n| UiValue::Length(Length::SafeInset(edge, n))),
        );
    }
    let split = text.find(|ch: char| !matches!(ch, '0'..='9' | '+' | '-' | '.' | 'e' | 'E'))?;
    let (number, unit) = text.split_at(split);
    if number.is_empty() || !UNITS.contains(&unit) {
        return None;
    }
    Some(
        number
            .parse()
            .ok()
            .and_then(|number| unit_value(unit, number)),
    )
}

fn hex_color(hex: &str) -> Option<Color> {
    let rgba = match hex.len() {
        6 => (u32::from_str_radix(hex, 16).ok()? << 8) | 0xff,
        8 => u32::from_str_radix(hex, 16).ok()?,
        _ => return None,
    };
    if hex.starts_with('+') {
        return None;
    }
    let [r, g, b, a] = rgba.to_be_bytes();
    Some(Color::from_srgb8(r, g, b, a))
}

fn is_asset(field: &str) -> bool {
    matches!(
        field,
        "material" | "texture" | "atlas" | "font" | "font-src" | "image" | "src"
    ) || field.starts_with("cue-")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestEntry {
    pub name: SmolStr,
    pub span: SourceSpan,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BlueprintManifest {
    pub read_paths: Vec<ManifestEntry>,
    pub write_paths: Vec<ManifestEntry>,
    pub actions: Vec<ManifestEntry>,
    pub templates: Vec<ManifestEntry>,
    pub assets: Vec<ManifestEntry>,
}

impl UiBlueprint {
    pub fn extract_manifest(&self) -> Result<BlueprintManifest, BlueprintError> {
        let mut scan = ManifestScan {
            source: self,
            paths: PathInterner::new(),
            out: BlueprintManifest::default(),
        };
        let mut locals = Vec::new();
        for import in &self.imports {
            let uri = self.asset_uri(import.span.file_id, &import.uri);
            record(&mut scan.out.assets, uri.as_str(), import.span);
        }
        for nodes in [
            &self.tokens,
            &self.themes,
            &self.keyframes,
            &self.states,
            &self.computed,
            &self.externs,
            &self.actions,
        ] {
            for node in nodes {
                let Some(entry) = node.arg(0) else { continue };
                let Some(name) = entry.as_str() else { continue };
                let span = entry.span;
                match node.tag.as_str() {
                    "extern" => record(&mut scan.out.read_paths, name, span),
                    "action" => record(&mut scan.out.actions, name, span),
                    "state" | "computed" => {
                        let path = self.canonical_name(span.file_id, name);
                        record(&mut scan.out.write_paths, &path, span);
                    }
                    _ => {}
                }
            }
            scan.nodes(nodes, &mut locals)?;
        }
        for style in &self.styles {
            scan.nodes(&style.properties, &mut locals)?;
        }
        let arguments = self.template_arguments(&mut scan.out.templates);
        for template in &self.templates {
            record(&mut scan.out.templates, &template.name, template.span);
            locals.clear();
            locals.extend(arguments.get(&template.name).into_iter().flatten().copied());
            scan.nodes(&template.roots, &mut locals)?;
        }
        Ok(scan.out)
    }

    fn template_arguments(
        &self,
        references: &mut Vec<ManifestEntry>,
    ) -> FxHashMap<SmolStr, FxHashSet<&str>> {
        let mut scopes = FxHashMap::<_, FxHashSet<_>>::default();
        let mut nodes: Vec<_> = self
            .templates
            .iter()
            .flat_map(|template| &template.roots)
            .collect();
        while let Some(node) = nodes.pop() {
            nodes.extend(&node.children);
            if node.tag != "use" {
                continue;
            }
            let Some(entry) = node.arg(0) else { continue };
            let Some(name) = entry.as_str() else { continue };
            let callee = self.canonical_name(entry.span.file_id, name);
            record(references, &callee, entry.span);
            let names = node
                .entries
                .iter()
                .filter_map(|entry| entry.name.as_deref());
            let args = names.filter(|name| !matches!(*name, "id" | "key"));
            let args: FxHashSet<_> = args.collect();
            // A name can still resolve through the caller when a `use` omits it.
            scopes
                .entry(callee.into())
                .and_modify(|common| common.retain(|name| args.contains(name)))
                .or_insert(args);
        }
        scopes
    }
}

fn record(entries: &mut Vec<ManifestEntry>, name: &str, span: SourceSpan) {
    let name = SmolStr::new(name);
    entries.push(ManifestEntry { name, span });
}

struct ManifestScan<'a> {
    source: &'a UiBlueprint,
    paths: PathInterner,
    out: BlueprintManifest,
}

impl ManifestScan<'_> {
    fn nodes<'a>(&mut self, nodes: &'a [BlueprintNode], locals: &mut Vec<&'a str>) -> Parsed<()> {
        for node in nodes {
            for entry in node.entries.iter() {
                self.entry(&node.tag, entry, locals)?;
            }
            let depth = locals.len();
            if node.tag == "for" {
                locals.extend(node.prop("item").and_then(BlueprintEntry::as_str));
            }
            self.nodes(&node.children, locals)?;
            locals.truncate(depth);
        }
        Ok(())
    }

    fn entry(&mut self, tag: &str, entry: &BlueprintEntry, locals: &[&str]) -> Parsed<()> {
        let out = &mut self.out;
        let span = entry.span;
        let field = entry.name.as_deref().unwrap_or(tag);
        let write = field.starts_with("bind:");
        match &entry.value {
            PropExpr::Binding(source) => {
                let expr = CompiledExpr::compile(source, |path| self.paths.intern(path));
                let expr =
                    expr.map_err(|error| BlueprintError::invalid(span, error.to_string()))?;
                if write && !matches!(expr, CompiledExpr::Direct(_)) {
                    return Err(BlueprintError::invalid(
                        span,
                        "two-way binding requires a path",
                    ));
                }
                for path in expr.dependencies().filter_map(|id| self.paths.resolve(id)) {
                    let head = path.split_once('.').map_or(path, |(head, _)| head);
                    if locals.contains(&head) {
                        continue;
                    }
                    let path = self.source.canonical_token(span.file_id, path);
                    record(&mut out.read_paths, &path, span);
                    if write {
                        record(&mut out.write_paths, &path, span);
                    }
                }
            }
            PropExpr::Token(token) => {
                let token = self.source.canonical_token(span.file_id, token);
                record(&mut out.read_paths, &token, span);
            }
            PropExpr::Localize(_) => record(&mut out.read_paths, "$locale.rev", span),
            PropExpr::Literal(UiValue::Str(text))
                if entry.name.is_some() && field.starts_with("on-") =>
            {
                record(&mut out.actions, text, span);
            }
            PropExpr::Asset(uri) => {
                let uri = self.source.asset_uri(span.file_id, uri);
                record(&mut out.assets, uri.as_str(), span);
            }
            _ => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hud_and_editor_fret_kdl_blueprints() {
        let hud = parse_blueprint(include_str!("../../../examples/hud.fret")).unwrap();
        let editor = parse_blueprint(include_str!("../../../examples/editor.fret")).unwrap();
        assert_eq!(hud.styles.len(), 2);
        assert_eq!(hud.templates[0].name, "PlayerHud");
        assert_eq!(editor.templates[0].name, "EditorWorkspace");
        let panel = &hud.templates[0].roots[0].children[0];
        let binding = &panel.children[0].prop("value").unwrap().value;
        assert_eq!(*binding, PropExpr::Binding("{player.name}".into()));
        let action = panel.children[2].prop("on-click").unwrap();
        assert_eq!(action.as_str(), Some("cast_skill"));
    }

    #[test]
    fn retains_entry_order_annotations_and_spans() {
        let source = r##"// café
style "#main" {
    transition bg duration=(ms)180 (meta)ease-out duration="0.2s"
    width (pct)50 "100vw" "safe-top+12" $ui::width "#18181bcc"
}
"##;
        let ui = parse_blueprint_with_file_id(source, 27).unwrap();
        let raw = KdlDocument::parse_v2(source).unwrap();
        let style = &ui.styles[0];
        assert_eq!(style.span.start, source.find("style").unwrap());
        let transition = &style.properties[0];
        let raw_entries = raw.nodes()[0].children().unwrap().nodes()[0].entries();
        assert_eq!(transition.entries.len(), raw_entries.len());
        for (entry, raw) in transition.entries.iter().zip(raw_entries) {
            let span = raw.span();
            assert_eq!(entry.span, SourceSpan::new(27, span.offset(), span.len()));
            assert_eq!(entry.name.as_deref(), raw.name().map(KdlIdentifier::value));
            let annotation = raw.ty().map(KdlIdentifier::value);
            assert_eq!(entry.annotation.as_deref(), annotation);
        }
        assert_eq!(transition.arg(1).unwrap().as_str(), Some("ease-out"));
        let duration = &transition.prop("duration").unwrap().value;
        assert_eq!(*duration, PropExpr::Literal(UiValue::F64(200.0)));
        let token = &style.properties[1].entries[3].value;
        assert_eq!(*token, PropExpr::Token("$ui::width".into()));
        for value in [r##""#wrong""##, "180ms"] {
            let source = format!("style card {{ bg {value}; }}");
            let error = parse_blueprint_with_file_id(&source, 9).unwrap_err();
            assert_eq!(error.span().file_id, 9);
            assert!(error.span().start > 0 && error.span().len > 0);
        }
    }

    #[test]
    fn manifest_collects_external_paths_and_reference_sites() {
        let source = r#"
computed total "hp + bonus"
template Card { text "{title}" caption=(t)"hud.title"; }
template Hud {
    for item=row in="{rows}" key=id { use Card title="{row.name} ({hp})"; }
    input bind:value="{name}" on-edit=rename texture="100vw"
}
"#;
        let ui = parse_blueprint(source).unwrap();
        let manifest = ui.extract_manifest().unwrap();
        let reads = &manifest.read_paths;
        let paths: Vec<_> = reads.iter().map(|entry| entry.name.as_str()).collect();
        assert_eq!(paths, ["hp", "bonus", "$locale.rev", "rows", "hp", "name"]);
        let write = &manifest.write_paths[1];
        let span = write.span;
        assert_eq!(write.name, "name");
        let text = source[span.start..span.start + span.len].trim();
        assert_eq!(text, r#"bind:value="{name}""#);
        assert_eq!(manifest.actions[0].name, "rename");
        assert_eq!(manifest.assets[0].name, "100vw");
    }
}
