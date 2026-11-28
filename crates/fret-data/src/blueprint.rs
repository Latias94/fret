//! Strict KDL v2 parsing and source provenance for declarative `.fret` assets.

use crate::{
    asset::{AssetDependency, AssetUri},
    expr::CompiledExpr,
    value::{PathId, PathInterner, UiValue, is_system_token, token_path},
};
use PropExpr::*;
use fret_core::layout::{Length, SafeEdge};
use fret_render::Color;
use kdl::{KdlDocument, KdlEntry, KdlIdentifier, KdlNode, KdlValue};
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;
use smol_str::SmolStr;
use std::{borrow::Cow, sync::Arc};
use thiserror::Error;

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
    Expression(SmolStr),
    Binding(SmolStr),
    Token(SmolStr),
    Localize(SmolStr),
    Asset(AssetUri),
    #[doc(hidden)]
    Compiled(Arc<CompiledExpr>),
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
    pub(crate) fn compile(
        &self,
        mut resolve: impl FnMut(&str) -> PathId,
    ) -> Result<Option<CompiledExpr>, BlueprintError> {
        let expr = match &self.value {
            Literal(_) | Asset(_) => return Ok(None),
            Expression(code) => CompiledExpr::compile_expr(code, resolve),
            Binding(code) => CompiledExpr::compile_template(code, resolve),
            Token(token) => Ok(CompiledExpr::Direct(resolve(token))),
            Compiled(_) => return Err(invalid(self.span, "expected source expression")),
            Localize(key) => Ok(CompiledExpr::Localize {
                key: key.clone(),
                attr: None,
                args: Default::default(),
                fallback: None,
            }),
        };
        expr.map(Some)
            .map_err(|error| invalid(self.span, error.to_string()))
    }
}
pub(crate) fn use_argument(entry: &BlueprintEntry) -> Option<&str> {
    entry
        .name
        .as_deref()
        .filter(|name| !matches!(*name, "id" | "key" | "theme" | "fallback"))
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
    pub(crate) fn require_arg(&self, index: usize) -> Parsed<&BlueprintEntry> {
        self.arg(index)
            .ok_or_else(|| invalid(self.span, format!("missing argument {}", index + 1)))
    }
    pub(crate) fn name(&self) -> Parsed<&str> {
        let entry = self.require_arg(0)?;
        entry
            .as_str()
            .ok_or_else(|| invalid(entry.span, "expected a name"))
    }
    pub(crate) fn text(&self, name: &str) -> Option<&str> {
        self.prop(name)?.as_str()
    }
    pub(crate) fn import_uri(&self) -> Parsed<&AssetUri> {
        let entry = self.require_arg(0)?;
        match &entry.value {
            PropExpr::Asset(uri) => Ok(uri),
            _ => Err(invalid(entry.span, "expected an import URI")),
        }
    }
}
#[derive(Debug, Clone, PartialEq, Default)]
pub struct UiBlueprint {
    pub declarations: Vec<BlueprintNode>,
    pub dependencies: Vec<AssetDependency>,
}
impl UiBlueprint {
    pub fn declarations(&self, tag: &str) -> impl Iterator<Item = &BlueprintNode> {
        self.declarations.iter().filter(move |node| node.tag == tag)
    }
    fn source(&self, file: u32) -> Option<&AssetDependency> {
        self.dependencies
            .get(file as usize)
            .filter(|dep| dep.file_id == file)
    }
    pub(crate) fn asset_uri(&self, file: u32, uri: &AssetUri) -> AssetUri {
        self.source(file)
            .map_or_else(|| uri.clone(), |source| source.uri.resolve(uri))
    }
    pub fn namespace(&self, file_id: u32) -> &str {
        self.source(file_id)
            .map_or("", |dep| dep.namespace.as_str())
    }
    pub(crate) fn qualified<'a>(&self, node: &'a BlueprintNode) -> Parsed<Cow<'a, str>> {
        Ok(self.canonical_name(node.span.file_id, node.name()?))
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
        let qualified = !namespace.is_empty() && !is_system_token(token);
        if qualified && let Some(name) = token.strip_prefix('$') {
            return Cow::Owned(format!("${namespace}::{name}"));
        }
        Cow::Borrowed(token)
    }
}
#[derive(Debug, Error)]
#[error("{message} ({span:?})")]
pub struct BlueprintError {
    pub span: SourceSpan,
    pub message: String,
}
pub(crate) fn invalid(span: SourceSpan, message: impl Into<String>) -> BlueprintError {
    let message = message.into();
    BlueprintError { span, message }
}
type Parsed<T> = Result<T, BlueprintError>;

pub fn parse_blueprint(source: &str) -> Parsed<UiBlueprint> {
    parse_blueprint_with_file_id(source, 0)
}
pub fn parse_blueprint_with_file_id(source: &str, file_id: u32) -> Parsed<UiBlueprint> {
    let doc = KdlDocument::parse_v2(source).map_err(|error| {
        let Some(note) = error.diagnostics.first() else {
            return invalid(SourceSpan::new(file_id, 0, source.len()), error.to_string());
        };
        let message = note.message.as_deref().or(note.label.as_deref());
        let span = SourceSpan::new(file_id, note.span.offset(), note.span.len());
        invalid(span, message.unwrap_or("invalid KDL v2 syntax"))
    })?;
    let declarations = doc
        .nodes()
        .iter()
        .map(|node| parse_node(node, file_id, Scope::File));
    Ok(UiBlueprint {
        declarations: declarations.collect::<Parsed<_>>()?,
        ..UiBlueprint::default()
    })
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Scope {
    File,
    Theme,
    Template,
    Tokens,
    Style,
}
#[derive(Clone, Copy, PartialEq)]
enum Input {
    Name,
    Uri,
    Expr,
    Value,
}

fn parse_node(raw: &KdlNode, file: u32, scope: Scope) -> Parsed<BlueprintNode> {
    use Input::*;
    use Scope::*;
    let tag = raw.name().value();
    let span = SourceSpan::new(file, raw.span().offset(), raw.span().len());
    let (signature, block): (&[Input], _) = match (scope, tag) {
        (File, "extern") => (&[Name, Name], None),
        (File, "import") => (&[Uri], None),
        (File, "theme") => (&[Name], Some(Theme)),
        (File, "template") => (&[Name], Some(Template)),
        (File | Theme, "style") | (File, "keyframes") => (&[Name], Some(Style)),
        (File | Theme, "tokens") => (&[], Some(Tokens)),
        (File, "state") => (&[Name, Value], None),
        (File, "computed") => (&[Name, Expr], None),
        (Template, "if") => (&[Expr], Some(Template)),
        (Template, "for") => (&[], Some(Template)),
        (File, "action") | (Template, "use" | "slot") => (&[Name], None),
        (File, _) => return Err(invalid(span, format!("unknown declaration `{tag}`"))),
        (Tokens | Theme, _) => (&[Value], None),
        _ => (&[], None),
    };
    let is_loop = scope == Template && tag == "for";
    let mut positional = signature.iter().copied();
    let motion = scope == Style && matches!(tag, "transition" | "animation");
    let has_named_duration = motion && raw.get("duration").is_some();
    let mut arg_index = 0;
    let mut entries = Vec::with_capacity(raw.entries().len());
    for entry in raw.entries() {
        let span = SourceSpan::new(file, entry.span().offset(), entry.span().len());
        let name = entry.name().map(KdlIdentifier::value);
        let role = match name {
            None => positional.next().unwrap_or(Value),
            Some("as") if (scope, tag) == (File, "import") => Name,
            Some("item" | "key") if is_loop => Name,
            Some("in") if is_loop => Expr,
            Some(name) if name.starts_with("bind:") => Expr,
            _ => Value,
        };
        let field = name.unwrap_or(tag);
        let duration =
            name == Some("duration") || name.is_none() && !has_named_duration && arg_index == 1;
        arg_index += usize::from(name.is_none());
        if motion && duration && !duration_unit(entry) {
            return Err(invalid(
                span,
                "motion durations require a quoted unit or (ms)/(s)",
            ));
        }
        let coerce = if scope == Template {
            tag != "use" && name.is_some_and(typed_property)
        } else {
            !text_property(field) || signature == [Value] && name.is_none()
        };
        let value = parse_value(entry, field, role, coerce, span)?;
        if tag == "extern"
            && name == Some("read-only")
            && !matches!(value, Literal(UiValue::Bool(_)))
        {
            return Err(invalid(span, "expected a boolean"));
        }
        let commit = matches!(&value, Literal(UiValue::Str(text)) if matches!(text.as_ref(), "change" | "blur" | "enter"));
        if scope == Template && name == Some("commit") && !commit {
            return Err(invalid(span, "expected change, blur, or enter"));
        }
        entries.push(BlueprintEntry {
            name: name.map(Into::into),
            value,
            annotation: entry.ty().map(|value| value.value().into()),
            span,
        });
    }
    if let Some(missing) = positional.next() {
        let message = match missing {
            Value if tag == "state" => "requires an initial value",
            Value => "requires a token value",
            Expr => "requires an expression",
            _ => "requires a name",
        };
        return Err(invalid(span, message));
    }
    if block.is_some() && raw.children().is_none() {
        return Err(invalid(span, "requires a child block"));
    }
    let next = block.unwrap_or(if scope == Template { Template } else { Style });
    let children = raw.children().into_iter().flat_map(KdlDocument::nodes);
    let node = BlueprintNode {
        tag: tag.into(),
        entries: entries.into(),
        children: children
            .map(|node| parse_node(node, file, next))
            .collect::<Parsed<_>>()?,
        span,
    };
    let missing = |field| node.prop(field).is_none();
    if is_loop && ["item", "key", "in"].into_iter().any(missing) {
        return Err(invalid(span, "`for` requires `item`, `key` and `in`"));
    }
    Ok(node)
}

fn duration_unit(entry: &KdlEntry) -> bool {
    entry
        .ty()
        .is_some_and(|unit| matches!(unit.value(), "ms" | "s"))
        || entry.value().as_string().is_some_and(|text| {
            text.ends_with('s')
                && entry
                    .format()
                    .is_some_and(|format| format.value_repr != text)
        })
}

fn parse_value(
    entry: &KdlEntry,
    field: &str,
    role: Input,
    coerce: bool,
    span: SourceSpan,
) -> Parsed<PropExpr> {
    use KdlValue::*;
    let raw = entry.value();
    let error = |message| invalid(span, message);
    let annotation = entry.ty().map_or("", KdlIdentifier::value);
    if annotation == "t" {
        let key = raw
            .as_string()
            .filter(|key| matches!(role, Input::Expr | Input::Value) && !key.trim().is_empty());
        return key
            .map(|key| Localize(key.into()))
            .ok_or_else(|| error("expected a translation key"));
    }
    let unit = if annotation == "pct" { "%" } else { annotation };
    let number = raw
        .as_float()
        .or_else(|| raw.as_integer().map(|n| n as f64));
    if let Some(value) = unit_value(unit, number) {
        return value
            .filter(|_| role == Input::Value)
            .map(Literal)
            .ok_or_else(|| error("invalid unit number"));
    }
    let asset = |text: &str| {
        AssetUri::new(text)
            .map(Asset)
            .map_err(|e| invalid(span, e.to_string()))
    };
    let text = match (role, raw) {
        (Input::Name, String(name)) if field == "as" && !namespace_segment(name) => {
            return Err(error("invalid import alias"));
        }
        (Input::Name, String(name)) if !name.trim().is_empty() => {
            return Ok(Literal(UiValue::Str(name.as_str().into())));
        }
        (Input::Name, _) => return Err(error("expected a name")),
        (Input::Expr, String(text)) => return Ok(Expression(text.as_str().into())),
        (Input::Expr, _) => return Err(error("expected an expression")),
        (Input::Uri, String(text)) => return asset(text),
        (Input::Uri, _) => return Err(error("expected an asset URI")),
        (Input::Value, Integer(n)) => {
            let n = i64::try_from(*n).map_err(|_| error("integer outside i64 range"))?;
            return Ok(Literal(UiValue::I64(n)));
        }
        (Input::Value, Float(n)) => return Ok(Literal(UiValue::F64(*n))),
        (Input::Value, Bool(value)) => return Ok(Literal(UiValue::Bool(*value))),
        (Input::Value, Null) => return Ok(Literal(UiValue::Null)),
        (Input::Value, String(text)) => text.as_str(),
    };
    let bare = entry.format().is_some_and(|f| f.value_repr == text);
    if bare && let Some(token) = text.strip_prefix('$') {
        let mut parts = token.split("::").flat_map(|part| part.split('.'));
        if !parts.all(namespace_segment) {
            return Err(error("invalid token reference"));
        }
        return Ok(Token(text.into()));
    }
    if text.contains('{') {
        return Ok(Binding(text.into()));
    }
    if is_asset(field) {
        return asset(text);
    }
    match coerce.then(|| literal_string(text)).flatten() {
        Some(Some(value)) if !bare => Ok(Literal(value)),
        Some(_) => Err(error("expected a quoted hex color or unit")),
        None => Ok(Literal(UiValue::Str(text.into()))),
    }
}
const TEXT_FIELDS: &str =
    "value text label font-family locale haptic class id item key commit fallback";
const TYPED_FIELDS: &str = "bg background color tint text-color border-color width height gap radius border-width shadow-blur font-size font-weight flex-grow flex-shrink opacity duration delay z-index tab-index translate-x translate-y scale-x scale-y rotation";
fn text_property(name: &str) -> bool {
    let mut fields = TEXT_FIELDS.split_ascii_whitespace();
    name.starts_with("on-") || fields.any(|field| field == name)
}
pub(crate) fn typed_property(name: &str) -> bool {
    let mut fields = TYPED_FIELDS.split_ascii_whitespace();
    let edge = matches!(name.split('-').next(), Some("margin" | "padding" | "inset"));
    edge || fields.any(|field| field == name)
}
pub(crate) fn namespace_segment(text: &str) -> bool {
    let valid = |ch: char| ch.is_alphanumeric() || matches!(ch, '-' | '_');
    !text.is_empty() && text.chars().all(valid)
}
// The outer option marks a recognized unit, even if the number is invalid.
fn unit_value(unit: &str, value: Option<f64>) -> Option<Option<UiValue>> {
    if matches!(unit, "ms" | "s") {
        let scale = if unit == "s" { 1000.0 } else { 1.0 };
        let ms = value.map(|v| v * scale).filter(|v| v.is_finite());
        return Some(ms.map(UiValue::F64));
    }
    let length = match unit {
        "px" => Length::Px,
        "%" => Length::Percent,
        "vw" => Length::Vw,
        "vh" => Length::Vh,
        "vmin" => Length::Vmin,
        "vmax" => Length::Vmax,
        "rem" => Length::Rem,
        _ => return None,
    };
    let scale = if unit == "%" { 100.0 } else { 1.0 };
    let value = value.map(|v| (v / scale) as f32).filter(|v| v.is_finite());
    Some(value.map(|v| UiValue::Length(length(v))))
}
pub(crate) fn literal_string(text: &str) -> Option<Option<UiValue>> {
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
            "start" => SafeEdge::InlineStart,
            "end" => SafeEdge::InlineEnd,
            _ => return None,
        };
        let offset = if offset.is_empty() { "0" } else { offset };
        let offset = offset.parse::<f32>().ok().filter(|n| n.is_finite());
        return Some(offset.map(|n| UiValue::Length(Length::SafeInset(edge, n))));
    }
    let split = text.find(|ch: char| !matches!(ch, '0'..='9' | '+' | '-' | '.' | 'e' | 'E'))?;
    let (number, unit) = text.split_at(split);
    if !number.bytes().any(|byte| byte.is_ascii_digit()) {
        return None;
    }
    unit_value(unit, number.parse().ok())
}
fn hex_color(hex: &str) -> Option<Color> {
    let rgba = u32::from_str_radix(hex, 16).ok()?;
    let rgba = match hex.len() {
        6 if !hex.starts_with('+') => (rgba << 8) | 0xff,
        8 if !hex.starts_with('+') => rgba,
        _ => return None,
    };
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
struct Manifest<'a> {
    source: &'a UiBlueprint,
    symbols: PathInterner,
    local_paths: FxHashSet<SmolStr>,
    calls: FxHashMap<SmolStr, Vec<Call<'a>>>,
    out: BlueprintManifest,
}
struct Call<'a> {
    caller: SmolStr,
    node: &'a BlueprintNode,
    locals: SmallVec<[&'a str; 4]>,
}
impl Call<'_> {
    fn argument(&self, name: &str) -> Option<&BlueprintEntry> {
        self.node
            .prop(name)
            .filter(|entry| use_argument(entry).is_some())
    }
}
impl UiBlueprint {
    pub fn extract_manifest(&self) -> Parsed<BlueprintManifest> {
        let local_paths = self
            .declarations
            .iter()
            .filter(|node| matches!(node.tag.as_str(), "state" | "computed"))
            .filter_map(|node| node.arg(0))
            .filter_map(|entry| {
                let name = entry.as_str()?;
                Some(self.canonical_name(entry.span.file_id, name).into())
            })
            .collect();
        let mut scan = Manifest {
            source: self,
            symbols: PathInterner::default(),
            local_paths,
            calls: FxHashMap::default(),
            out: BlueprintManifest::default(),
        };
        let mut locals = SmallVec::new();
        for node in self.declarations("template") {
            let caller = SmolStr::new(self.qualified(node)?);
            walk_nodes(&node.children, &mut locals, &mut |node, locals| {
                if node.tag == "use" {
                    let name = self.qualified(node)?;
                    record(&mut scan.out.templates, &name, node.require_arg(0)?.span);
                    scan.calls.entry(name.into()).or_default().push(Call {
                        caller: caller.clone(),
                        node,
                        locals: SmallVec::from_slice(locals),
                    });
                }
                Ok(())
            })?;
        }
        for node in self.declarations("import") {
            scan.asset(node.import_uri()?, node.span);
        }
        for node in &self.declarations {
            let tag = node.tag.as_str();
            if tag == "import" {
                continue;
            }
            let mut template = Cow::Borrowed("");
            if let Some(entry) = node.arg(0)
                && let Some(name) = entry.as_str()
            {
                let canonical = self.canonical_name(entry.span.file_id, name);
                match tag {
                    "state" | "computed" => {
                        record(&mut scan.out.write_paths, &canonical, entry.span)
                    }
                    "extern" => record(&mut scan.out.read_paths, name, entry.span),
                    "action" => record(&mut scan.out.actions, name, entry.span),
                    "template" => {
                        record(&mut scan.out.templates, &canonical, node.span);
                        template = canonical;
                    }
                    _ => {}
                }
            }
            let body: &[BlueprintNode] = match tag {
                "style" | "template" => &node.children,
                _ => std::slice::from_ref(node),
            };
            walk_nodes(body, &mut locals, &mut |node, locals| {
                node.entries
                    .iter()
                    .try_for_each(|entry| scan.entry(&template, entry, locals))
            })?;
        }
        Ok(scan.out)
    }
}
fn record(entries: &mut Vec<ManifestEntry>, name: &str, span: SourceSpan) {
    let name = name.into();
    entries.push(ManifestEntry { name, span });
}
pub(crate) fn path_head(path: &str) -> &str {
    path.split_once('.').map_or(path, |(head, _)| head)
}
pub(crate) fn walk_nodes<'a>(
    nodes: &'a [BlueprintNode],
    locals: &mut SmallVec<[&'a str; 4]>,
    visit: &mut impl FnMut(&'a BlueprintNode, &[&'a str]) -> Parsed<()>,
) -> Parsed<()> {
    let depth = locals.len();
    for node in nodes {
        visit(node, locals)?;
        if node.tag == "for" {
            locals.extend(node.text("item"));
        }
        walk_nodes(&node.children, locals, visit)?;
        locals.truncate(depth);
    }
    Ok(())
}
impl Manifest<'_> {
    fn asset(&mut self, uri: &AssetUri, span: SourceSpan) {
        let uri = self.source.asset_uri(span.file_id, uri);
        record(&mut self.out.assets, uri.as_str(), span);
    }
    fn entry(&mut self, template: &str, entry: &BlueprintEntry, locals: &[&str]) -> Parsed<()> {
        let span = entry.span;
        let field = entry.name.as_deref().unwrap_or_default();
        if let PropExpr::Asset(uri) = &entry.value {
            self.asset(uri, span);
        } else if field.starts_with("on-")
            && let Some(action) = entry.as_str()
        {
            record(&mut self.out.actions, action, span);
        }
        let expr = entry.compile(|path| self.symbols.intern(path))?;
        if field.starts_with("bind:") {
            let path = expr
                .as_ref()
                .and_then(CompiledExpr::direct_path)
                .ok_or_else(|| invalid(span, "two-way binding requires a path"))?;
            if !locals.contains(&path_head(
                self.symbols.resolve(path).expect("compiled path"),
            )) {
                self.write_paths(template, path, span)?;
            }
        }
        if let Some(expr) = expr {
            let calls = self.calls.get(template);
            for id in expr.dependencies() {
                let path = self.symbols.resolve(id).expect("compiled path");
                let head = path_head(path);
                let provided =
                    calls.is_some_and(|all| all.iter().all(|call| call.argument(head).is_some()));
                if token_path(path) || !provided && !locals.contains(&head) {
                    let canonical = self.canonical_path(path, span);
                    record(&mut self.out.read_paths, &canonical, span);
                }
            }
        }
        Ok(())
    }
    fn canonical_path<'p>(&self, path: &'p str, span: SourceSpan) -> Cow<'p, str> {
        if token_path(path) {
            return self.source.canonical_token(span.file_id, path);
        }
        let local = self.source.canonical_name(span.file_id, path);
        if self.local_paths.contains(local.as_ref()) {
            local
        } else {
            Cow::Borrowed(path)
        }
    }
    fn write_paths(&mut self, template: &str, path: PathId, span: SourceSpan) -> Parsed<()> {
        let mut pending = vec![(template, path, span)];
        let mut seen = FxHashSet::default();
        while let Some((template, path, span)) = pending.pop() {
            if !seen.insert((template, path, span)) {
                continue;
            }
            let name = self.symbols.resolve(path).expect("compiled path");
            let name = SmolStr::new(name);
            let head = path_head(&name);
            let calls = self.calls.get(template);
            let mut free = calls.is_none();
            for call in calls.into_iter().flatten() {
                let Some(arg) = call.argument(head) else {
                    free = true;
                    continue;
                };
                let expr = arg.compile(|name| self.symbols.intern(name))?;
                let direct = expr.as_ref().and_then(CompiledExpr::direct_path);
                let Some(path) = direct.filter(|_| name == head) else {
                    continue;
                };
                let source = self.symbols.resolve(path).expect("compiled path");
                if !call.locals.contains(&path_head(source)) {
                    pending.push((&call.caller, path, arg.span));
                }
            }
            if free {
                let canonical = self.canonical_path(&name, span);
                record(&mut self.out.write_paths, &canonical, span);
            }
        }
        Ok(())
    }
}
