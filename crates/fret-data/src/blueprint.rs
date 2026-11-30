//! Strict KDL v2 parsing and source provenance for declarative `.fret` assets.

use crate::{
    asset::{AssetDependency, AssetUri},
    expr::CompiledExpr as Expr,
    macros::{accessors, data_records},
    value::{PathId, PathInterner, PathOrigin, UiValue, is_system_token, token_path},
};
use PropExpr::*;
use UiValue as V;
pub use fret_core::semantics::SourceSpan;
use fret_core::{
    CommitPolicy,
    layout::{Length, SafeEdge},
};
use fret_render::Color;
use kdl::{KdlDocument, KdlEntry, KdlIdentifier, KdlNode, KdlValue};
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;
use smol_str::SmolStr;
use std::{borrow::Cow, sync::Arc};
use thiserror::Error;

data_records! {
    [Clone, PartialEq] pub struct BlueprintEntry {
        pub name: Option<SmolStr>, pub value: PropExpr, pub annotation: Option<SmolStr>, pub span: SourceSpan,
    }
    [Clone, PartialEq] pub struct BlueprintNode {
        pub tag: SmolStr, pub entries: Arc<[BlueprintEntry]>, pub children: Vec<BlueprintNode>, pub span: SourceSpan,
    }
    [Clone, PartialEq, Default] pub struct UiBlueprint { pub declarations: Vec<BlueprintNode>, pub dependencies: Vec<AssetDependency> }
    [Clone, PartialEq, Eq] pub struct ManifestEntry { pub name: SmolStr, pub span: SourceSpan }
    [Clone, PartialEq, Eq, Default] pub struct BlueprintManifest {
        pub read_paths: Vec<ManifestEntry>, pub write_paths: Vec<ManifestEntry>, pub actions: Vec<ManifestEntry>,
        pub templates: Vec<ManifestEntry>, pub assets: Vec<ManifestEntry>,
    }
    [Clone, PartialEq] pub enum PropExpr {
        Literal(UiValue), Expression(SmolStr), Binding(SmolStr), Token(SmolStr), Localize(SmolStr), Asset(AssetUri),
        #[doc(hidden)] Compiled(Arc<Expr>),
    }
}
pub(crate) trait SpanCheck {
    fn ensure(self, condition: bool, message: &'static str) -> Parsed<()>;
}
impl SpanCheck for SourceSpan {
    accessors! {
        fn ensure(self, condition: bool, message: &'static str) -> Parsed<()> = need(condition.then_some(()), self, message);
    }
}
impl BlueprintEntry {
    accessors! {
        pub fn as_str(&self) -> Option<&str> = match &self.value {
            Literal(V::Str(text)) => Some(text),
            Asset(uri) => Some(uri.as_str()),
            _ => None,
        };
        pub(crate) fn literal(&self) -> Option<UiValue> = match &self.value {
            Literal(value) => Some(value.clone()),
            _ => self.as_str().map(|text| V::Str(text.into())),
        };
        pub(crate) fn constant(&self) -> Option<UiValue> = match &self.value {
            Compiled(expr) => expr.constant().cloned(),
            _ => self.literal(),
        };
        pub(crate) fn direct_path(&self) -> Option<PathId> = match &self.value {
            Compiled(expr) => expr.direct_path(),
            _ => None,
        };
        pub(crate) fn field(&self) -> &str = self.name.as_deref().unwrap_or("value");
        pub(crate) fn require_text(&self, message: &'static str) -> Parsed<&str> = self.need(self.as_str(), message);
        pub(crate) fn need<T>(&self, value: Option<T>, message: &'static str) -> Parsed<T> = need(value, self.span, message);
    }
    pub(crate) fn compile(&self, mut resolve: impl FnMut(&str) -> PathId) -> Parsed<Option<Expr>> {
        let expr = match &self.value {
            Literal(_) | Asset(_) => return Ok(None),
            Expression(code) => Expr::compile_expr(code, resolve),
            Binding(code) => Expr::compile_template(code, resolve),
            Token(token) => Ok(Expr::Direct(resolve(token))),
            Compiled(_) => return fail(self.span, "expected source expression"),
            Localize(key) => Ok(Expr::Localize {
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
accessors! {
    pub(crate) fn use_argument(entry: &BlueprintEntry) -> Option<&str> = entry.name.as_deref()
        .filter(|name| !matches!(*name, "id" | "key" | "theme" | "fallback"));
}
impl BlueprintNode {
    accessors! {
        pub fn prop(&self, name: &str) -> Option<&BlueprintEntry> =
            self.entries.iter().rfind(|entry| entry.name.as_deref() == Some(name));
        pub fn arg(&self, index: usize) -> Option<&BlueprintEntry> = self.args().nth(index);
        pub(crate) fn args(&self) -> impl Iterator<Item = &BlueprintEntry> =
            self.entries.iter().filter(|entry| entry.name.is_none());
        pub(crate) fn text(&self, name: &str) -> Option<&str> = self.prop(name)?.as_str();
        pub(crate) fn key(&self) -> Option<&str> = self.text("id").or_else(|| self.text("key").filter(|_| self.tag != "for"));
        fn use_parameter(&self, name: &str) -> Option<&BlueprintEntry> =
            self.prop(name).filter(|entry| use_argument(entry).is_some());
        fn named_arg(&self) -> Option<(&str, SourceSpan)> =
            self.arg(0).and_then(|entry| Some((entry.as_str()?, entry.span)));
        pub(crate) fn require_arg(&self, index: usize) -> Parsed<&BlueprintEntry> = self.arg(index)
            .ok_or_else(|| invalid(self.span, format!("missing argument {}", index + 1)));
        pub(crate) fn name(&self) -> Parsed<&str> = self.require_arg(0)?.require_text("expected a name");
        pub(crate) fn import_uri(&self) -> Parsed<&AssetUri> = {
            let entry = self.require_arg(0)?;
            match &entry.value { Asset(uri) => Ok(uri), _ => fail(entry.span, "expected an import URI") }
        };
        pub(crate) fn loop_inputs(&self) -> Parsed<(&BlueprintEntry, &str, &str)> = {
            let inputs = || Some((self.prop("in")?, self.text("item")?, self.text("key")?));
            need(inputs(), self.span, LOOP_INPUTS)
        };
        pub(crate) fn validate_host_slot(&self) -> Parsed<()> = self.span.ensure(
            self.tag != "host_slot" || self.text("id").is_some_and(|id| !id.is_empty()), "`host_slot` requires a literal `id`");
    }
}
impl UiBlueprint {
    accessors! {
        pub fn declarations(&self, tag: &str) -> impl Iterator<Item = &BlueprintNode> =
            self.declarations.iter().filter(move |node| node.tag == tag);
        fn source(&self, file: u32) -> Option<&AssetDependency> =
            self.dependencies.get(file as usize).filter(|dep| dep.file_id == file);
        pub fn namespace(&self, file: u32) -> &str = self.source(file).map_or("", |dep| dep.namespace.as_str());
        pub(crate) fn asset_uri(&self, file: u32, uri: &AssetUri) -> AssetUri = self.source(file)
            .map_or_else(|| uri.clone(), |source| source.uri.resolve(uri));
        pub(crate) fn qualified<'a>(&self, node: &'a BlueprintNode) -> Parsed<Cow<'a, str>> =
            Ok(self.canonical_name(node.span.file_id, node.name()?));
        /// Qualifies a declaration or a reference in its source namespace.
        pub fn canonical_name<'a>(&self, file_id: u32, name: &'a str) -> Cow<'a, str> =
            qualify(self.namespace(file_id), "", name, name);
        /// Resolves a source token reference to its canonical `DataStore` path.
        pub fn canonical_token<'a>(&self, file_id: u32, token: &'a str) -> Cow<'a, str> = token
            .strip_prefix('$').filter(|_| !is_system_token(token))
            .map_or(Cow::Borrowed(token), |name| qualify(self.namespace(file_id), "$", name, token));
        pub(crate) fn path_name<'a>(
            &self, file: u32, name: &'a str, is_local: impl FnOnce(&str) -> bool,
        ) -> (Cow<'a, str>, PathOrigin) = {
            if token_path(name) {
                return (self.canonical_token(file, name), PathOrigin::Token);
            }
            let local = self.canonical_name(file, name);
            if is_local(&local) { (local, PathOrigin::Local) } else { (Cow::Borrowed(name), PathOrigin::Host) }
        };
    }
}
#[derive(Debug, Error)]
#[error("{message} ({span:?})")]
pub struct BlueprintError {
    pub span: SourceSpan,
    pub message: String,
}
pub(crate) type Parsed<T> = Result<T, BlueprintError>;
accessors! {
    fn qualify<'a>(namespace: &str, prefix: &str, name: &str, original: &'a str) -> Cow<'a, str> = match namespace {
        "" => Cow::Borrowed(original),
        _ => Cow::Owned(format!("{prefix}{namespace}::{name}")),
    };
    pub(crate) fn invalid(span: SourceSpan, message: impl Into<String>) -> BlueprintError =
        BlueprintError { span, message: message.into() };
    pub(crate) fn fail<T>(span: SourceSpan, message: impl Into<String>) -> Parsed<T> = Err(invalid(span, message));
    pub(crate) fn need<T>(value: Option<T>, span: SourceSpan, message: &'static str) -> Parsed<T> =
        value.ok_or_else(|| invalid(span, message));
    pub(crate) fn source_span(file_id: u32, start: usize, len: usize) -> SourceSpan = SourceSpan { file_id, start, len };
    pub fn parse_blueprint(source: &str) -> Parsed<UiBlueprint> = parse_blueprint_with_file_id(source, 0);
    fn parse_nodes<'a>(nodes: impl IntoIterator<Item = &'a KdlNode>, file: u32, scope: Scope) -> Parsed<Vec<BlueprintNode>> =
        nodes.into_iter().map(|node| parse_node(node, file, scope)).collect();
    pub fn parse_blueprint_with_file_id(source: &str, file_id: u32) -> Parsed<UiBlueprint> = {
        let doc = KdlDocument::parse_v2(source).map_err(|error| match error.diagnostics.first() {
            Some(note) => {
                let message = note.message.as_deref().or(note.label.as_deref()).unwrap_or("invalid KDL v2 syntax");
                invalid(source_span(file_id, note.span.offset(), note.span.len()), message)
            }
            None => invalid(source_span(file_id, 0, source.len()), error.to_string()),
        })?;
        Ok(UiBlueprint { declarations: parse_nodes(doc.nodes(), file_id, File)?, ..UiBlueprint::default() })
    };
}
macro_rules! grammar_options {
    ($($name:ident { $($option:ident),+ }),+ $(,)?) => {
        $(#[derive(Clone, Copy, PartialEq, Eq)] enum $name { $($option),+ } use $name::*;)+
    };
}
grammar_options! {
    Scope { File, Theme, Template, Tokens, Style },
    Input { Name, Uri, Code, Value },
}

const LOOP_INPUTS: &str = "`for` requires `item`, `key` and `in`";
fn syntax(scope: Scope, tag: &str) -> Option<(&'static [Input], Option<Scope>)> {
    Some(match (scope, tag) {
        (File, "extern") => (&[Name, Name], None),
        (File, "import") => (&[Uri], None),
        (File, "theme") => (&[Name], Some(Theme)),
        (File, "template") => (&[Name], Some(Template)),
        (File | Theme, "style") | (File, "keyframes") => (&[Name], Some(Style)),
        (File | Theme, "tokens") => (&[], Some(Tokens)),
        (File, "state") => (&[Name, Value], None),
        (File, "computed") => (&[Name, Code], None),
        (Template, "if") => (&[Code], Some(Template)),
        (Template, "for") => (&[], Some(Template)),
        (File, "action") | (Template, "use" | "slot") => (&[Name], None),
        (File, _) => return None,
        (Tokens | Theme, _) => (&[Value], None),
        _ => (&[], None),
    })
}
fn parse_node(raw: &KdlNode, file: u32, scope: Scope) -> Parsed<BlueprintNode> {
    let tag = raw.name().value();
    let location = raw.span();
    let span = source_span(file, location.offset(), location.len());
    let (signature, block) =
        syntax(scope, tag).ok_or_else(|| invalid(span, format!("unknown declaration `{tag}`")))?;
    let is_loop = scope == Template && tag == "for";
    let motion = scope == Style && matches!(tag, "transition" | "animation");
    let has_named_duration = motion && raw.get("duration").is_some();
    let mut position = 0;
    let mut entries = Vec::with_capacity(raw.len());
    for entry in raw.entries() {
        let location = entry.span();
        let span = source_span(file, location.offset(), location.len());
        let name = entry.name().map(KdlIdentifier::value);
        let role = match name {
            None => signature.get(position).copied().unwrap_or(Value),
            Some("as") if (scope, tag) == (File, "import") => Name,
            Some("item" | "key") if is_loop => Name,
            Some("in") if is_loop => Code,
            Some(name) if name.starts_with("bind:") => Code,
            _ => Value,
        };
        let field = name.unwrap_or(tag);
        let duration =
            name == Some("duration") || name.is_none() && !has_named_duration && position == 1;
        if motion && duration {
            span.ensure(
                duration_has_unit(entry),
                "motion durations require a quoted unit or (ms)/(s)",
            )?;
        }
        position += usize::from(name.is_none());
        let coerce = match (scope, edge_group(field)) {
            (Template, _) => tag != "use" && name.is_some_and(typed_property),
            (File, _) if tag == "state" => !entry
                .value()
                .as_string()
                .is_some_and(|text| text.starts_with('#') && hex_color(text).is_none()),
            (Style, Some((group, sides))) => edge_matches(field, group, sides),
            _ => !text_property(field) || signature == [Value] && name.is_none(),
        };
        let value = parse_value(entry, field, role, coerce, span)?;
        if (tag, name) == ("extern", Some("read-only")) {
            span.ensure(matches!(value, Literal(V::Bool(_))), "expected a boolean")?;
        }
        if scope == Template && name == Some("commit") {
            let valid = matches!(&value, Literal(V::Str(text)) if commit_policy(text).is_some());
            span.ensure(valid, "expected change, blur, or enter")?;
        }
        entries.push(BlueprintEntry {
            name: name.map(Into::into),
            value,
            annotation: entry.ty().map(|ty| ty.value().into()),
            span,
        });
    }
    if let Some(missing) = signature.get(position) {
        let message = match missing {
            Value if tag == "state" => "requires an initial value",
            Value => "requires a token value",
            Code => "requires an expression",
            _ => "requires a name",
        };
        return fail(span, message);
    }
    span.ensure(
        block.is_none() || raw.children().is_some(),
        "requires a child block",
    )?;
    let child_scope = block.unwrap_or(if scope == Template { Template } else { Style });
    let node = BlueprintNode {
        tag: tag.into(),
        entries: entries.into(),
        children: parse_nodes(raw.iter_children(), file, child_scope)?,
        span,
    };
    if is_loop {
        node.loop_inputs()?;
    }
    if scope == Template {
        node.validate_host_slot()?;
    }
    Ok(node)
}

accessors! {
    pub(crate) fn commit_policy(text: &str) -> Option<CommitPolicy> = match text {
        "change" => Some(CommitPolicy::Change),
        "blur" => Some(CommitPolicy::Blur),
        "enter" => Some(CommitPolicy::Enter),
        _ => None,
    };
    fn quoted(entry: &KdlEntry, text: &str) -> bool = entry.format().is_some_and(|format| format.value_repr != text);
    fn duration_has_unit(entry: &KdlEntry) -> bool = matches!(entry.ty().map(KdlIdentifier::value), Some("ms" | "s"))
        || entry.value().as_string().is_some_and(|text| text.ends_with('s') && quoted(entry, text));
    fn parse_asset(text: &str, span: SourceSpan) -> Parsed<PropExpr> =
        AssetUri::new(text).map(Asset).map_err(|error| invalid(span, error.to_string()));
    fn token_name(text: &str) -> bool = text.split("::").flat_map(|part| part.split('.')).all(namespace_segment);
    fn parse_value(entry: &KdlEntry, field: &str, role: Input, typed: bool, span: SourceSpan) -> Parsed<PropExpr> = {
        let raw = entry.value();
        let string = raw.as_string();
        let is_quoted = string.is_some_and(|text| quoted(entry, text));
        let unit = match entry.ty().map_or("", KdlIdentifier::value) {
            "t" => {
                let key = string.filter(|key| matches!(role, Code | Value) && !key.trim().is_empty());
                return need(key, span, "expected a translation key").map(|key| Localize(key.into()));
            }
            "color" => {
                let color = string
                    .filter(|_| is_quoted && role == Value)
                    .and_then(hex_color);
                return need(color.map(V::Color), span, "expected a quoted hex color").map(Literal);
            }
            "pct" => "%",
            unit => unit,
        };
        let number = || raw.as_float().or_else(|| raw.as_integer().map(|int| int as f64));
        if let Some(value) = unit_value(unit, number) {
            return need(value.filter(|_| role == Value), span, "invalid unit number").map(Literal);
        }
        Ok(Literal(match (role, raw) {
            (Name, KdlValue::String(name)) if field == "as" && !namespace_segment(name) => {
                return fail(span, "invalid import alias");
            }
            (Name, KdlValue::String(name)) if !name.trim().is_empty() => V::Str(name.as_str().into()),
            (Name, _) => return fail(span, "expected a name"),
            (Code, _) => return need(string, span, "expected an expression").map(|text| Expression(text.into())),
            (Uri, _) => return parse_asset(need(string, span, "expected an asset URI")?, span),
            (Value, KdlValue::Integer(int)) => V::I64(i64::try_from(*int).map_err(|_| invalid(span, "integer outside i64 range"))?),
            (Value, KdlValue::Float(value)) => V::F64(*value),
            (Value, KdlValue::Bool(value)) => V::Bool(*value),
            (Value, KdlValue::Null) => V::Null,
            (Value, KdlValue::String(text)) if !is_quoted && text.starts_with('$') => {
                span.ensure(token_name(&text[1..]), "invalid token reference")?;
                return Ok(Token(text.into()));
            }
            (Value, KdlValue::String(text)) if text.contains('{') => return Ok(Binding(text.into())),
            (Value, KdlValue::String(text)) if is_asset(field) => return parse_asset(text, span),
            (Value, KdlValue::String(text)) => match typed.then(|| literal_string(text)).flatten() {
                Some(Some(value)) if is_quoted => value,
                Some(_) => return fail(span, "expected a quoted hex color or unit"),
                None => V::Str(text.as_str().into()),
            },
        }))
    };
}
const TEXT_FIELDS: &str = "value text label font-family locale haptic class id item key commit fallback labelled-by described-by aria-label role cursor isolation blend-mode";
const TYPED_FIELDS: &str = "bg background color tint text-color border-color rim-color ring-color ring-width ring-offset shadow-offset-x shadow-offset-y shadow-spread shadow-color gradient-angle gradient-start gradient-end backdrop-blur width height min-width max-width min-height max-height line-height letter-spacing gap radius border-width shadow-blur font-size font-weight flex-grow flex-shrink opacity duration delay z-index tab-index translate-x translate-y scale-x scale-y rotation";
accessors! {
    fn has_field(table: &str, name: &str) -> bool = table.split_ascii_whitespace().any(|field| field == name);
    fn text_property(name: &str) -> bool = name.starts_with("on-") || has_field(TEXT_FIELDS, name);
    pub(crate) fn typed_property(name: &str) -> bool = edges(name).is_some() || has_field(TYPED_FIELDS, name);
    fn is_asset(field: &str) -> bool = field.starts_with("cue-")
        || matches!(field, "material" | "texture" | "atlas" | "font" | "font-src" | "image" | "src");
}
macro_rules! edge_groups {
    ($group:expr; $($part:literal),+) => {
        Some(match $group {
            "padding" => &[$(concat!("padding-", $part)),+],
            "margin" => &[$(concat!("margin-", $part)),+],
            "inset" => &[$(concat!("inset-", $part)),+],
            _ => return None,
        })
    };
}
accessors! {
    fn edge_group(name: &str) -> Option<(&str, &'static [&'static str; 6])> = {
        let group = name.split_once('-').map_or(name, |(group, _)| group);
        edge_groups!(group; "start", "end", "top", "bottom", "left", "right").map(|sides| (group, sides))
    };
    fn edge_matches(name: &str, group: &str, sides: &[&str]) -> bool = name == group || sides.contains(&name);
    pub(crate) fn edges(name: &str) -> Option<(&str, &'static [&'static str; 6])> =
        edge_group(name).filter(|(group, sides)| edge_matches(name, group, *sides));
    pub(crate) fn namespace_segment(text: &str) -> bool =
        !text.is_empty() && text.chars().all(|ch| ch.is_alphanumeric() || matches!(ch, '-' | '_'));
    // The outer option marks a recognized unit, even if the number is invalid.
    fn unit_value(unit: &str, value: impl FnOnce() -> Option<f64>) -> Option<Option<UiValue>> = {
        if matches!(unit, "ms" | "s") {
            let scale = if unit == "s" { 1000.0 } else { 1.0 };
            let ms = value().map(|v| v * scale).filter(|v| v.is_finite());
            return Some(ms.map(V::F64));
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
        let value = value().map(|v| v as f32).filter(|v| v.is_finite());
        Some(value.map(|v| V::Length(length(v))))
    };
    pub(crate) fn literal_string(text: &str) -> Option<Option<UiValue>> = {
        if text.starts_with('#') {
            return Some(hex_color(text).map(V::Color));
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
            let offset = if offset.is_empty() { Ok(0.0) } else { offset.parse::<f32>() };
            return Some(offset.ok().filter(|n| n.is_finite()).map(|n| V::Length(Length::SafeInset(edge, n))));
        }
        let split = text.find(|ch: char| !matches!(ch, '0'..='9' | '+' | '-' | '.' | 'e' | 'E'))?;
        let (number, unit) = text.split_at(split);
        if !number.bytes().any(|byte| byte.is_ascii_digit()) {
            return None;
        }
        unit_value(unit, || number.parse().ok())
    };
    fn hex_color(text: &str) -> Option<Color> = {
        let hex = text.strip_prefix('#')?;
        (!hex.starts_with('+')).then_some(())?;
        let rgba = u32::from_str_radix(hex, 16).ok()?;
        let [r, g, b, a] = match hex.len() {
            6 => (rgba << 8 | 0xff).to_be_bytes(),
            8 => rgba.to_be_bytes(),
            _ => return None,
        };
        Some(Color::from_srgb8(r, g, b, a))
    };
}

struct Manifest<'a> {
    source: &'a UiBlueprint,
    symbols: PathInterner,
    local_paths: FxHashSet<SmolStr>,
    calls: FxHashMap<SmolStr, Vec<Call<'a>>>,
    out: BlueprintManifest,
}
type Locals<'a> = SmallVec<[&'a str; 4]>;
struct Call<'a> {
    caller: SmolStr,
    node: &'a BlueprintNode,
    locals: Locals<'a>,
}
impl UiBlueprint {
    /// Describes the document's host dependencies, with `Main` treated as an entry point.
    pub fn extract_manifest(&self) -> Parsed<BlueprintManifest> {
        self.manifest_for("Main")
    }

    pub(crate) fn manifest_for(&self, entry: &str) -> Parsed<BlueprintManifest> {
        let mut scan = Manifest {
            source: self,
            symbols: PathInterner::default(),
            local_paths: FxHashSet::default(),
            calls: FxHashMap::default(),
            out: BlueprintManifest::default(),
        };
        let mut locals = Locals::new();
        for node in &self.declarations {
            match node.tag.as_str() {
                "template" => scan.index_calls(node, &mut locals)?,
                "import" => scan.asset(node.import_uri()?, node.span),
                "state" | "computed" => scan.local_paths.extend(
                    node.named_arg()
                        .map(|(name, _)| self.canonical_name(node.span.file_id, name).into()),
                ),
                _ => {}
            }
        }
        scan.calls.remove(entry);
        for node in self.declarations.iter().filter(|node| node.tag != "import") {
            let template = scan.declaration(node);
            let body = match node.tag.as_str() {
                "style" | "template" => node.children.as_slice(),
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
accessors! {
    fn record(entries: &mut Vec<ManifestEntry>, name: impl Into<SmolStr>, span: SourceSpan) -> () =
        entries.push(ManifestEntry { name: name.into(), span });
    pub(crate) fn path_head(path: &str) -> &str = path.split_once('.').map_or(path, |(head, _)| head);
    fn supplied_by_all(calls: Option<&[Call<'_>]>, head: &str) -> bool = calls.is_some_and(|calls|
        calls.iter().all(|call| call.node.use_parameter(head).is_some()));
}
fn walk_nodes<'a>(
    nodes: &'a [BlueprintNode],
    locals: &mut Locals<'a>,
    visit: &mut impl FnMut(&'a BlueprintNode, &Locals<'a>) -> Parsed<()>,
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
impl<'a> Manifest<'a> {
    accessors! {
        fn symbol(&self, id: PathId) -> &str = self.symbols.resolve(id).expect("compiled path");
        fn asset(&mut self, uri: &AssetUri, span: SourceSpan) -> () =
            record(&mut self.out.assets, self.source.asset_uri(span.file_id, uri).as_str(), span);
        fn canonical_path(&self, path: &str, span: SourceSpan) -> SmolStr =
            self.source.path_name(span.file_id, path, |name| self.local_paths.contains(name)).0.into();
    }
    fn declaration<'n>(&mut self, node: &'n BlueprintNode) -> Cow<'n, str> {
        let Some((name, span)) = node.named_arg() else {
            return "".into();
        };
        let out = &mut self.out;
        let tag = node.tag.as_str();
        let canonical = || self.source.canonical_name(node.span.file_id, name);
        match tag {
            "state" | "computed" => record(&mut out.write_paths, canonical(), span),
            "extern" => record(&mut out.read_paths, name, span),
            "action" => record(&mut out.actions, name, span),
            "template" => {
                let template = canonical();
                record(&mut out.templates, template.as_ref(), node.span);
                return template;
            }
            _ => {}
        }
        "".into()
    }
    fn entry(&mut self, template: &str, entry: &BlueprintEntry, locals: &[&str]) -> Parsed<()> {
        let span = entry.span;
        let field = entry.field();
        if let Asset(uri) = &entry.value {
            self.asset(uri, span);
        }
        if field.starts_with("on-")
            && let Some(action) = entry.as_str()
        {
            record(&mut self.out.actions, action, span);
        }
        let expr = entry.compile(|path| self.symbols.intern(path))?;
        if field.starts_with("bind:") {
            let direct = expr.as_ref().and_then(Expr::direct_path);
            let path = entry.need(direct, "two-way binding requires a path")?;
            if !locals.contains(&path_head(self.symbol(path))) {
                self.write_paths(template, path, span)?;
            }
        }
        let calls = self.calls.get(template).map(Vec::as_slice);
        for id in expr.iter().flat_map(Expr::dependencies) {
            let path = self.symbol(id);
            let head = path_head(path);
            let local = || locals.contains(&head) || supplied_by_all(calls, head);
            if token_path(path) || !local() {
                let name = self.canonical_path(path, span);
                record(&mut self.out.read_paths, name, span);
            }
        }
        Ok(())
    }
    fn write_paths(&mut self, template: &str, path: PathId, span: SourceSpan) -> Parsed<()> {
        let mut pending = vec![(template, path, span)];
        let mut seen = FxHashSet::default();
        while let Some((template, path, span)) = pending.pop() {
            if !seen.insert((template, path, span)) {
                continue;
            }
            let name = SmolStr::new(self.symbol(path));
            let head = path_head(&name);
            let calls = self.calls.get(template).map_or(&[][..], Vec::as_slice);
            let mut free = calls.is_empty();
            for call in calls {
                let Some(arg) = call.node.use_parameter(head) else {
                    free = true;
                    continue;
                };
                let expr = arg.compile(|name| self.symbols.intern(name))?;
                if let Some(path) = expr.and_then(|expr| expr.direct_path())
                    && name == head
                    && !call.locals.contains(&path_head(self.symbol(path)))
                {
                    pending.push((&call.caller, path, arg.span));
                }
            }
            if free {
                let canonical = self.canonical_path(&name, span);
                record(&mut self.out.write_paths, canonical, span);
            }
        }
        Ok(())
    }
    fn index_calls(&mut self, caller: &'a BlueprintNode, locals: &mut Locals<'a>) -> Parsed<()> {
        let caller_name = SmolStr::from(self.source.qualified(caller)?);
        walk_nodes(&caller.children, locals, &mut |node, locals| {
            if node.tag == "use" {
                let callee = SmolStr::from(self.source.qualified(node)?);
                record(
                    &mut self.out.templates,
                    callee.clone(),
                    node.require_arg(0)?.span,
                );
                self.calls.entry(callee).or_default().push(Call {
                    caller: caller_name.clone(),
                    node,
                    locals: locals.clone(),
                });
            }
            Ok(())
        })
    }
}
