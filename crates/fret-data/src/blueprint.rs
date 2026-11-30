//! Strict KDL v2 parsing and source provenance for declarative `.fret` assets.

mod syntax;

use crate::{
    asset::{AssetDependency, AssetRef, AssetUri},
    expr::CompiledExpr as Expr,
    macros::{accessors, data_records},
    patch::CompiledModule,
    schema::{PropSchema, PropType, edge_group, edges},
    value::{
        PathId, PathInterner, PathOrigin, UiValue, is_asset_path, is_system_token, token_path,
    },
};
use PropExpr::*;
use UiValue as V;
pub use fret_core::semantics::SourceSpan;
use fret_core::{
    CommitPolicy,
    layout::{Length, SafeEdge},
};
use fret_render::Color;
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;
use smol_str::SmolStr;
use std::{borrow::Cow, sync::Arc};
use syntax::{RawEntry, RawKind, RawNode};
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
        Literal(UiValue), Expression(SmolStr), Binding(SmolStr), Token(SmolStr), Localize(SmolStr), Asset(AssetRef),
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
        pub(crate) fn field(&self) -> &str = self.name.as_deref().unwrap_or("value");
        pub(crate) fn require_text(&self, message: &'static str) -> Parsed<&str> = self.need(self.as_str(), message);
        pub(crate) fn need<T>(&self, value: Option<T>, message: &'static str) -> Parsed<T> = need(value, self.span, message);
    }
    pub(crate) fn compile(&self, mut resolve: impl FnMut(&str) -> PathId) -> Parsed<Option<Expr>> {
        let expr = match &self.value {
            Literal(_) | Asset(_) => return Ok(None),
            Expression(code) if self.field().starts_with("bind:") => {
                Expr::compile_binding_target(code, resolve)
            }
            Expression(code) => Expr::compile_expr(code, resolve),
            Binding(code) => Expr::compile_template(code, resolve),
            Token(token) => Ok(Expr::Direct(resolve(token))),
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
        .filter(|name| !matches!(*name, "id" | "key" | "theme" | "fallback" | "when"));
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
        pub(crate) fn import_uri(&self) -> Parsed<&AssetRef> = {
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
        pub(crate) fn asset_uri(&self, span: SourceSpan, reference: &AssetRef) -> Parsed<AssetUri> = self.source(span.file_id)
            .map_or_else(|| AssetUri::new(reference.as_str()), |source| source.uri.resolve(reference))
            .map_err(|error| invalid(span, error.to_string()));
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
            if is_asset_path(name) { return (Cow::Borrowed(name), PathOrigin::Asset); }
            if token_path(name) {
                return (self.canonical_token(file, name), PathOrigin::Token);
            }
            let local = self.canonical_name(file, name);
            if is_local(&local) { (local, PathOrigin::Local) } else { (Cow::Borrowed(name), PathOrigin::Host) }
        };
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    pub span: SourceSpan,
    pub uri: Option<SmolStr>,
    pub line: usize,
    pub column: usize,
    pub snippet: SmolStr,
    pub message: String,
    pub suggestion: Option<SmolStr>,
}

impl std::fmt::Display for Diagnostic {
    fn fmt(&self, output: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            output,
            "{}:{}:{}: {}",
            self.uri.as_deref().unwrap_or("<source>"),
            self.line,
            self.column,
            self.message
        )?;
        if let Some(suggestion) = &self.suggestion {
            write!(output, "; did you mean `{suggestion}`?")?;
        }
        let column = self.column.min(self.snippet.chars().count().max(1));
        write!(output, "\n{}\n{caret:>column$}", self.snippet, caret = '^')
    }
}

#[derive(Debug, Error)]
#[error("{}", self.summary())]
pub struct BlueprintError {
    pub span: SourceSpan,
    pub message: String,
    pub diagnostics: Vec<Diagnostic>,
}

impl BlueprintError {
    pub fn new(span: SourceSpan, message: impl Into<String>) -> Self {
        Self {
            span,
            message: message.into(),
            diagnostics: Vec::new(),
        }
    }

    fn summary(&self) -> impl std::fmt::Display + '_ {
        struct Summary<'a>(&'a BlueprintError);
        impl std::fmt::Display for Summary<'_> {
            fn fmt(&self, output: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                let error = self.0;
                if error.diagnostics.is_empty() {
                    return write!(output, "{} ({:?})", error.message, error.span);
                }
                for (index, diagnostic) in error.diagnostics.iter().enumerate() {
                    if index != 0 {
                        writeln!(output)?;
                    }
                    write!(output, "{diagnostic}")?;
                }
                Ok(())
            }
        }
        Summary(self)
    }
}

pub(crate) type Parsed<T> = Result<T, BlueprintError>;
accessors! {
    fn qualify<'a>(namespace: &str, prefix: &str, name: &str, original: &'a str) -> Cow<'a, str> = match namespace {
        "" => Cow::Borrowed(original),
        _ => Cow::Owned(format!("{prefix}{namespace}::{name}")),
    };
    pub(crate) fn invalid(span: SourceSpan, message: impl Into<String>) -> BlueprintError =
        BlueprintError::new(span, message);
    pub(crate) fn fail<T>(span: SourceSpan, message: impl Into<String>) -> Parsed<T> = Err(invalid(span, message));
    pub(crate) fn need<T>(value: Option<T>, span: SourceSpan, message: &'static str) -> Parsed<T> =
        value.ok_or_else(|| invalid(span, message));
    pub(crate) fn source_span(file_id: u32, start: usize, len: usize) -> SourceSpan = SourceSpan { file_id, start, len };
    pub fn parse_blueprint(source: &str) -> Parsed<UiBlueprint> = parse_blueprint_with_file_id(source, 0);
    pub fn parse_blueprint_with_file_id(source: &str, file_id: u32) -> Parsed<UiBlueprint> = parse_blueprint_document(source, file_id, None);
}

pub(crate) fn parse_blueprint_document(
    source: &str,
    file_id: u32,
    uri: Option<&str>,
) -> Parsed<UiBlueprint> {
    let (nodes, errors) = syntax::parse(source);
    let mut context = ParseContext {
        file_id,
        source,
        uri,
        diagnostics: Vec::new(),
    };
    for error in errors {
        context.report(invalid(context.span(&error.span), error.message), None);
    }
    let declarations = context.nodes(&nodes, File);
    if context.diagnostics.is_empty() {
        Ok(UiBlueprint {
            declarations,
            ..UiBlueprint::default()
        })
    } else {
        context
            .diagnostics
            .sort_by_key(|diagnostic| diagnostic.span.start);
        let first = &context.diagnostics[0];
        Err(BlueprintError {
            span: first.span,
            message: first.message.clone(),
            diagnostics: context.diagnostics,
        })
    }
}

const DECLARATIONS: &[&str] = &[
    "action",
    "computed",
    "extern",
    "import",
    "keyframes",
    "state",
    "style",
    "template",
    "theme",
    "tokens",
];

struct ParseContext<'a> {
    file_id: u32,
    source: &'a str,
    uri: Option<&'a str>,
    diagnostics: Vec<Diagnostic>,
}

impl ParseContext<'_> {
    fn span(&self, range: &std::ops::Range<usize>) -> SourceSpan {
        source_span(self.file_id, range.start, range.len())
    }

    fn nodes(&mut self, nodes: &[RawNode<'_>], scope: Scope) -> Vec<BlueprintNode> {
        nodes
            .iter()
            .filter_map(|node| match parse_node(self, node, scope) {
                Ok(node) => Some(node),
                Err(error) => {
                    let suggestion = (scope == File && syntax(scope, &node.name).is_none())
                        .then(|| closest_declaration(&node.name))
                        .flatten();
                    self.report(error, suggestion);
                    None
                }
            })
            .collect()
    }

    fn report(&mut self, error: BlueprintError, suggestion: Option<SmolStr>) {
        if self.diagnostics.len() == 32 {
            return;
        }
        let before = &self.source[..self
            .source
            .floor_char_boundary(error.span.start.min(self.source.len()))];
        let prefix = before
            .rsplit(['\n', '\r', '\u{0085}', '\u{000c}', '\u{2028}', '\u{2029}'])
            .next()
            .unwrap_or_default();
        let line_start = before.len() - prefix.len();
        let snippet = self.source[line_start..]
            .split(['\n', '\r', '\u{0085}', '\u{000c}', '\u{2028}', '\u{2029}'])
            .next()
            .unwrap_or_default();
        let snippet = &snippet[..snippet.floor_char_boundary(snippet.len().min(256))];
        let line = before
            .match_indices(['\n', '\r', '\u{0085}', '\u{000c}', '\u{2028}', '\u{2029}'])
            .filter(|(index, newline)| {
                *newline != "\r" || before.as_bytes().get(index + 1) != Some(&b'\n')
            })
            .count()
            + 1;
        let column = prefix.chars().count() + 1;
        self.diagnostics.push(Diagnostic {
            span: error.span,
            uri: self.uri.map(Into::into),
            line,
            column,
            snippet: snippet.into(),
            message: error.message,
            suggestion,
        });
    }
}

fn closest_declaration(name: &str) -> Option<SmolStr> {
    if !name.is_ascii() || name.len() > 16 {
        return None;
    }
    DECLARATIONS
        .iter()
        .filter_map(|&word| {
            let mut row = [0; 10];
            for (index, cost) in row.iter_mut().enumerate() {
                *cost = index;
            }
            for (left_index, left) in name.bytes().enumerate() {
                let mut diagonal = row[0];
                row[0] = left_index + 1;
                for (right_index, right) in word.bytes().enumerate() {
                    let index = right_index + 1;
                    let previous = row[index];
                    row[index] = (row[index - 1] + 1)
                        .min(previous + 1)
                        .min(diagonal + usize::from(left != right));
                    diagonal = previous;
                }
            }
            let distance = row[word.len()];
            (distance <= 2).then_some((distance, word))
        })
        .min()
        .map(|(_, word)| word.into())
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
        (File | Theme, "import") => (&[Uri], None),
        (File, "theme") => (&[Name], Some(Theme)),
        (File, "template") => (&[Name], Some(Template)),
        (File | Theme, "style") | (File, "keyframes") => (&[Name], Some(Style)),
        (File | Theme, "tokens") => (&[], Some(Tokens)),
        (File, "state") => (&[Name, Value], None),
        (File, "computed") => (&[Name, Code], None),
        (Template, "if" | "else-if") => (&[Code], Some(Template)),
        (Template, "for" | "else") => (&[], Some(Template)),
        (Template, "param") => (&[Name], None),
        (File, "action") | (Template, "use" | "slot") => (&[Name], None),
        (File, _) => return None,
        (Tokens | Theme, _) => (&[Value], None),
        _ => (&[], None),
    })
}
fn parse_node(
    context: &mut ParseContext<'_>,
    raw: &RawNode<'_>,
    scope: Scope,
) -> Parsed<BlueprintNode> {
    let tag = raw.name.as_ref();
    let span = context.span(&raw.span);
    let (signature, block) =
        syntax(scope, tag).ok_or_else(|| invalid(span, format!("unknown declaration `{tag}`")))?;
    let is_loop = scope == Template && tag == "for";
    let motion = scope == Style && matches!(tag, "transition" | "animation");
    let has_named_duration = motion
        && raw
            .entries
            .iter()
            .any(|entry| entry.name.as_deref() == Some("duration"));
    let mut position = 0;
    let mut entries = SmallVec::<[BlueprintEntry; 6]>::new();
    for entry in &raw.entries {
        let span = context.span(&entry.span);
        let name = entry.name.as_deref();
        let role = match name {
            None => signature.get(position).copied().unwrap_or(Value),
            Some("as") if tag == "import" && matches!(scope, File | Theme) => Name,
            Some("item" | "key") if is_loop => Name,
            Some("in") if is_loop => Code,
            Some("when") if scope == Template => Code,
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
            (File, _) if tag == "state" => false,
            (Style, Some(_)) => edges(field).is_some(),
            _ => {
                PropSchema::lookup(tag, field).kind != PropType::Text
                    || signature == [Value] && name.is_none()
            }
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
            annotation: entry.annotation.as_deref().map(Into::into),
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
        block.is_none() || raw.children.is_some(),
        "requires a child block",
    )?;
    let child_scope = block.unwrap_or(if scope == Template { Template } else { Style });
    let node = BlueprintNode {
        tag: tag.into(),
        entries: entries.into_iter().collect(),
        children: raw
            .children
            .as_deref()
            .map_or_else(Vec::new, |nodes| context.nodes(nodes, child_scope)),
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
    fn duration_has_unit(entry: &RawEntry<'_>) -> bool = matches!(entry.annotation.as_deref(), Some("ms" | "s"))
        || entry.value.quoted && matches!(&entry.value.kind, RawKind::String(text) if text.ends_with('s'));
    fn parse_asset(text: &str, span: SourceSpan) -> Parsed<PropExpr> =
        AssetRef::new(text).map(Asset).map_err(|error| invalid(span, error.to_string()));
    fn token_name(text: &str) -> bool = text.split("::").flat_map(|part| part.split('.')).all(namespace_segment);
    fn parse_value(entry: &RawEntry<'_>, field: &str, role: Input, typed: bool, span: SourceSpan) -> Parsed<PropExpr> = {
        let raw = &entry.value.kind;
        let string = match raw { RawKind::String(text) => Some(text.as_ref()), _ => None };
        let is_quoted = entry.value.quoted;
        let unit = match entry.annotation.as_deref().unwrap_or_default() {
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
        let number = || match raw { RawKind::Integer(value) => Some(*value as f64), RawKind::Float(value) => Some(*value), _ => None };
        if let Some(value) = unit_value(unit, number) {
            return need(value.filter(|_| role == Value), span, "invalid unit number").map(Literal);
        }
        Ok(Literal(match (role, raw) {
            (Name, RawKind::String(name)) if field == "as" && !namespace_segment(name) => {
                return fail(span, "invalid import alias");
            }
            (Name, RawKind::String(name)) if !name.trim().is_empty() => V::Str(name.as_ref().into()),
            (Name, _) => return fail(span, "expected a name"),
            (Code, _) => return need(string, span, "expected an expression").map(|text| Expression(text.into())),
            (Uri, _) => return parse_asset(need(string, span, "expected an asset URI")?, span),
            (Value, RawKind::Integer(int)) => V::I64(i64::try_from(*int).map_err(|_| invalid(span, "integer outside i64 range"))?),
            (Value, RawKind::Float(value)) => V::F64(*value),
            (Value, RawKind::Bool(value)) => V::Bool(*value),
            (Value, RawKind::Null) => V::Null,
            (Value, RawKind::String(text)) if !is_quoted && text.starts_with('$') => {
                span.ensure(token_name(&text[1..]), "invalid token reference")?;
                return Ok(Token(text.as_ref().into()));
            }
            (Value, RawKind::String(text)) if text.contains(['{', '}']) => return Ok(Binding(text.as_ref().into())),
            (Value, RawKind::String(text)) if PropSchema::lookup("", field).kind == PropType::Asset => return parse_asset(text, span),
            (Value, RawKind::String(text)) => match typed.then(|| literal_string(text)).flatten() {
                Some(Some(value)) if is_quoted => value,
                Some(_) => return fail(span, "expected a quoted hex color or unit"),
                None => V::Str(text.as_ref().into()),
            },
        }))
    };
}
accessors! {
    pub(crate) fn typed_property(name: &str) -> bool = PropSchema::lookup("", name).kind.coerces_literal();
}
accessors! {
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
    module: Option<&'a CompiledModule>,
    symbols: PathInterner,
    local_paths: FxHashSet<SmolStr>,
    calls: FxHashMap<SmolStr, Vec<Call<'a>>>,
    provided: FxHashMap<SmolStr, FxHashSet<&'a str>>,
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
        self.manifest_for("Main", None)
    }

    pub(crate) fn manifest_for(
        &self,
        entry: &str,
        module: Option<&CompiledModule>,
    ) -> Parsed<BlueprintManifest> {
        let mut scan = Manifest {
            source: self,
            module,
            symbols: PathInterner::default(),
            local_paths: FxHashSet::default(),
            calls: FxHashMap::default(),
            provided: FxHashMap::default(),
            out: BlueprintManifest::default(),
        };
        let mut locals = Locals::new();
        let mut forward = FxHashMap::<SmolStr, Vec<SmolStr>>::default();
        for node in &self.declarations {
            match node.tag.as_str() {
                "template" => scan.index_calls(node, &mut locals, &mut forward)?,
                "import" => scan.asset(node.import_uri()?, node.span)?,
                "state" | "computed" => scan.local_paths.extend(
                    node.named_arg()
                        .map(|(name, _)| self.canonical_name(node.span.file_id, name).into()),
                ),
                _ => {}
            }
        }
        let mut reachable = FxHashSet::default();
        if module.is_some() {
            let mut pending = vec![SmolStr::new(entry)];
            while let Some(next) = pending.pop() {
                if reachable.insert(next.clone()) {
                    pending.extend(forward.get(&next).into_iter().flatten().cloned());
                }
            }
            scan.calls.retain(|_, calls| {
                calls.retain(|call| reachable.contains(&call.caller));
                !calls.is_empty()
            });
        }
        scan.calls.remove(entry);
        for (name, calls) in &scan.calls {
            let mut calls = calls.iter();
            if let Some(first) = calls.next() {
                let mut params: FxHashSet<_> =
                    first.node.entries.iter().filter_map(use_argument).collect();
                for call in calls {
                    params.retain(|param| call.node.use_parameter(param).is_some());
                }
                scan.provided.insert(name.clone(), params);
            }
        }
        for node in self.declarations.iter().filter(|node| node.tag != "import") {
            if module.is_some()
                && node.tag == "template"
                && !reachable.contains(self.qualified(node)?.as_ref())
            {
                continue;
            }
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
            locals.push("index");
        }
        walk_nodes(&node.children, locals, visit)?;
        locals.truncate(depth);
    }
    Ok(())
}
impl<'a> Manifest<'a> {
    accessors! {
        fn symbol(&self, id: PathId) -> &str = self.module.map_or(&self.symbols, CompiledModule::symbols).resolve(id).expect("compiled path");
        fn asset(&mut self, reference: &AssetRef, span: SourceSpan) -> Parsed<()> = {
            let uri = self.source.asset_uri(span, reference)?;
            record(&mut self.out.assets, uri.as_str(), span);
            Ok(())
        };
        fn canonical_path(&self, path: &str, span: SourceSpan) -> SmolStr =
            self.source.path_name(span.file_id, path, |name| self.local_paths.contains(name)).0.into();
    }
    fn expression(&mut self, entry: &BlueprintEntry) -> Parsed<Option<Expr>> {
        if let Some(module) = self.module {
            return Ok(module.expression(entry).cloned().or_else(|| {
                let Token(name) = &entry.value else {
                    return None;
                };
                module.symbols().id(name).map(Expr::Direct)
            }));
        }
        entry.compile(|path| self.symbols.intern(path))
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
            self.asset(uri, span)?;
        }
        if field.starts_with("on-")
            && let Some(action) = entry.as_str()
        {
            record(&mut self.out.actions, action, span);
        }
        let expr = self.expression(entry)?;
        if field.starts_with("bind:") {
            let direct = expr.as_ref().and_then(Expr::direct_path);
            let path = entry.need(direct, "two-way binding requires a path")?;
            if !locals.contains(&path_head(self.symbol(path))) {
                self.write_paths(template, path, span)?;
            }
        }
        let provided = self.provided.get(template);
        for id in expr.iter().flat_map(Expr::dependencies) {
            let path = self.symbol(id);
            if path.starts_with("@slot:") {
                continue;
            }
            let head = path_head(path);
            let local =
                || locals.contains(&head) || provided.is_some_and(|params| params.contains(head));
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
                let expr = if let Some(module) = self.module {
                    module.expression(arg).cloned()
                } else {
                    arg.compile(|name| self.symbols.intern(name))?
                };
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
    fn index_calls(
        &mut self,
        caller: &'a BlueprintNode,
        locals: &mut Locals<'a>,
        forward: &mut FxHashMap<SmolStr, Vec<SmolStr>>,
    ) -> Parsed<()> {
        let caller_name = SmolStr::from(self.source.qualified(caller)?);
        walk_nodes(&caller.children, locals, &mut |node, locals| {
            if node.tag == "use" {
                let callee = SmolStr::from(self.source.qualified(node)?);
                if self.module.is_none() {
                    record(
                        &mut self.out.templates,
                        callee.clone(),
                        node.require_arg(0)?.span,
                    );
                }
                forward
                    .entry(caller_name.clone())
                    .or_default()
                    .push(callee.clone());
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
