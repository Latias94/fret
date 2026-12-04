//! Strict KDL v2 parsing and source provenance for declarative `.fret` assets.

mod diagnostics;
mod source;
mod syntax;

pub use diagnostics::{BlueprintError, Diagnostic};
pub use source::{SourceSnapshot, SourceStore};

use crate::{
    asset::{AssetDependency, AssetRef, AssetUri, PackageRoots},
    expr::{
        CompiledExpr as Expr, NativeExprOptions, NativeLocalization, NativeValueType, PathAccess,
        PathAccessError, VectorChannel,
    },
    macros::{accessors, data_records},
    patch::extract_manifest,
    schema::{PropSchema, PropType, edge_group, edges, property_kind},
    value::{PathId, PathOrigin, UiValue, is_asset_path, is_system_token, token_path},
};
use PropExpr::*;
use UiValue as V;
pub use fret_core::semantics::SourceSpan;
use fret_core::{
    CommitPolicy,
    layout::{Length, SafeEdge},
};
use fret_render::Color;
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use smallvec::SmallVec;
use smol_str::SmolStr;
use std::{borrow::Cow, sync::Arc};
use syntax::{RawEntry, RawKind, RawNode};

#[derive(Serialize, Deserialize)]
#[serde(remote = "SourceSpan")]
pub(crate) struct SourceSpanWire {
    file_id: u32,
    start: usize,
    len: usize,
}

data_records! {
    [Clone, PartialEq, Serialize, Deserialize] pub struct BlueprintEntry {
        pub name: Option<SmolStr>, pub value: PropExpr, pub annotation: Option<SmolStr>,
        #[serde(with = "SourceSpanWire")] pub span: SourceSpan,
    }
    [Clone, PartialEq, Serialize, Deserialize] pub struct BlueprintNode {
        pub tag: SmolStr, pub entries: Arc<[BlueprintEntry]>, pub children: Vec<BlueprintNode>,
        #[serde(with = "SourceSpanWire")] pub span: SourceSpan,
        pub exported: bool, pub has_block: bool,
    }
    [Clone, PartialEq, Default] pub struct UiBlueprint {
        pub declarations: Vec<BlueprintNode>, pub dependencies: Vec<AssetDependency>,
        /// Exact asset snapshots indexed by the file IDs of this load's source projections.
        pub source_snapshots: Vec<Arc<SourceSnapshot>>,
        /// Package boundaries used when resolving assets in this source.
        pub package_roots: PackageRoots,
        /// Selects native compilation and validation for this document and its edits.
        pub native: bool,
        /// Host-supplied localization profiles indexed by the declaring file's projection ID.
        pub native_localization: FxHashMap<u32, Arc<NativeLocalization>>,
    }
    [Clone, PartialEq, Eq] pub struct ManifestEntry {
        pub name: SmolStr, pub span: SourceSpan,
        /// A component access to `name`, the canonical base path.
        pub channel: Option<VectorChannel>,
        /// A declaration owned by a template instance.
        pub instance_local: bool,
        /// The declaring `state` node for an instance-local access, even when forwarded through a parameter or slot.
        pub local_declaration: Option<SourceSpan>,
    }
    [Clone, PartialEq, Eq, Default] pub struct BlueprintManifest {
        pub read_paths: Vec<ManifestEntry>, pub write_paths: Vec<ManifestEntry>, pub actions: Vec<ManifestEntry>,
        pub templates: Vec<ManifestEntry>, pub assets: Vec<ManifestEntry>,
    }
    [Clone, PartialEq, Serialize, Deserialize] pub enum PropExpr {
        Literal(UiValue), Expression(SmolStr), Binding(SmolStr), Token(SmolStr), Localize(SmolStr), Asset(AssetRef),
        NativeExpression(SmolStr),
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
    pub(crate) fn compile_with_native_options(
        &self,
        mut resolve: impl FnMut(&str) -> Result<PathAccess<PathId>, PathAccessError>,
        declared_type: impl FnMut(&str) -> Option<NativeValueType>,
        options: NativeExprOptions<'_>,
        match_domain: impl FnMut(&fret_syntax::SyntaxNode) -> Option<crate::expr::NativeMatchDomain>,
    ) -> Parsed<Option<Expr>> {
        let expr = match &self.value {
            Literal(_) | Asset(_) => return Ok(None),
            Expression(code) if self.field().starts_with("bind:") => {
                if crate::expr::SelfMetric::parse(code.trim().trim_matches(['{', '}']).trim())
                    .is_some()
                {
                    return fail(self.span, "node-local layout metrics are read-only");
                }
                return resolve(code)
                    .map(Expr::from_path_access)
                    .map(Some)
                    .map_err(|error| invalid(self.span, error.to_string()));
            }
            Expression(code) => Expr::compile_expr_with_access(code, resolve),
            NativeExpression(code) => Expr::compile_native_expr_with_match_domains(
                code,
                resolve,
                declared_type,
                options,
                match_domain,
            ),
            Binding(code) => Expr::compile_template_with_access(code, resolve),
            Token(token) => {
                return resolve(token)
                    .map(Expr::from_path_access)
                    .map(Some)
                    .map_err(|error| invalid(self.span, error.to_string()));
            }
            Localize(key) => Ok(Expr::localize_literal(key.clone())),
        };
        expr.map(Some).map_err(|error| {
            let span = if matches!(self.value, NativeExpression(_)) {
                source_span(
                    self.span.file_id,
                    self.span.start + error.offset.min(self.span.len),
                    self.span.len.saturating_sub(error.offset),
                )
            } else {
                self.span
            };
            invalid(span, error.to_string())
        })
    }
}
accessors! {
    pub(crate) fn use_argument(entry: &BlueprintEntry) -> Option<&str> = entry.name.as_deref()
        .filter(|name| !name.starts_with('@') && !matches!(*name, "id" | "key" | "theme" | "fallback" | "when" | "merge-props"));
}

pub(crate) fn parameter_name(argument: &str) -> &str {
    argument.strip_prefix("bind:").unwrap_or(argument)
}

impl BlueprintNode {
    accessors! {
        pub fn prop(&self, name: &str) -> Option<&BlueprintEntry> =
            self.entries.iter().rfind(|entry| entry.name.as_deref() == Some(name));
        pub fn arg(&self, index: usize) -> Option<&BlueprintEntry> = self.args().nth(index);
        pub(crate) fn args(&self) -> impl Iterator<Item = &BlueprintEntry> =
            self.entries.iter().filter(|entry| entry.name.is_none());
        pub(crate) fn text(&self, name: &str) -> Option<&str> = self.prop(name)?.as_str();
        pub(crate) fn authored_id(&self) -> Option<&str> = (self.tag != "render-slot").then(|| self.text("@handle").or_else(|| self.text("id"))).flatten();
        pub(crate) fn key(&self) -> Option<&str> = self.text("@site-key").or_else(|| self.text("key").filter(|_| self.tag != "for")).or_else(|| self.authored_id());
        pub(crate) fn require_arg(&self, index: usize) -> Parsed<&BlueprintEntry> = self.arg(index)
            .ok_or_else(|| invalid(self.span, format!("missing argument {}", index + 1)));
        pub(crate) fn name(&self) -> Parsed<&str> = match self.arg(0) {
            None if self.tag == "slot" => Ok("default"),
            _ => self.require_arg(0)?.require_text("expected a name"),
        };
        pub(crate) fn flag(&self, name: &str) -> bool = self.prop(name)
            .is_some_and(|entry| matches!(entry.value, Literal(V::Bool(true))));
        pub(crate) fn slot_input(&self) -> bool = self.tag == "slot" && self.has_block;
        pub(crate) fn import_uri(&self) -> Parsed<&AssetRef> = {
            let entry = self.require_arg(0)?;
            match &entry.value { Asset(uri) => Ok(uri), _ => fail(entry.span, "expected an import URI") }
        };
        pub(crate) fn loop_inputs(&self) -> Parsed<(&BlueprintEntry, &str, &str)> = {
            let inputs = || Some((self.prop("in")?, self.text("item")?, self.text("key")?));
            need(inputs(), self.span, LOOP_INPUTS)
        };
        pub(crate) fn validate_host_slot(&self) -> Parsed<()> = self.span.ensure(
            self.tag != "host_slot" || self.text("key").or_else(|| self.text("id")).is_some_and(|id| !id.is_empty()), "`host_slot` requires a literal key");
    }
}
impl UiBlueprint {
    /// Supplies Native localization options for a source file or one of its projections.
    pub fn with_native_localization(mut self, file_id: u32, profile: NativeLocalization) -> Self {
        self.native_localization.insert(file_id, Arc::new(profile));
        self
    }

    accessors! {
        pub fn declarations(&self, tag: &str) -> impl Iterator<Item = &BlueprintNode> =
            self.declarations.iter().filter(move |node| node.tag == tag);
        fn source(&self, file: u32) -> Option<&AssetDependency> =
            self.dependencies.get(file as usize).filter(|dep| dep.file_id == file);
        /// Returns the exact revision for a span from this loaded blueprint.
        pub fn source_snapshot(&self, file_id: u32) -> Option<&SourceSnapshot> =
            self.source_snapshots.get(file_id as usize).map(Arc::as_ref);
        pub fn namespace(&self, file: u32) -> &str = self.source(file).map_or("", |dep| dep.namespace.as_str());
        pub(crate) fn asset_uri(&self, span: SourceSpan, reference: &AssetRef) -> Parsed<AssetUri> = self.source(span.file_id)
            .map_or_else(|| self.package_roots.resolve(reference.as_str()), |source| self.package_roots.resolve_ref(&source.uri, reference))
            .map_err(|error| invalid(span, error.to_string()));
        pub(crate) fn qualified<'a>(&self, node: &'a BlueprintNode) -> Parsed<Cow<'a, str>> = {
            let name = node.name()?;
            let file = node.span.file_id;
            Ok(if matches!(node.tag.as_str(), "state" | "computed") && !node.exported {
                self.private_local_name(file, name).unwrap_or_else(|| self.canonical_name(file, name))
            } else {
                self.canonical_name(file, name)
            })
        };
        /// Qualifies a declaration or a reference in its source namespace.
        pub fn canonical_name<'a>(&self, file_id: u32, name: &'a str) -> Cow<'a, str> =
            qualify(self.namespace(file_id), "", name, name);
        /// Resolves a source token reference to its canonical `DataStore` path.
        pub fn canonical_token<'a>(&self, file_id: u32, token: &'a str) -> Cow<'a, str> = token
            .strip_prefix('$').filter(|_| !is_system_token(token))
            .map_or(Cow::Borrowed(token), |name| qualify(self.namespace(file_id), "$", name, token));
        pub(crate) fn path_name<'a>(
            &self, file: u32, name: &'a str, is_local: impl Fn(&str) -> bool,
        ) -> (Cow<'a, str>, PathOrigin) = {
            if is_asset_path(name) { return (Cow::Borrowed(name), PathOrigin::Asset); }
            if token_path(name) {
                return (self.canonical_token(file, name), PathOrigin::Token);
            }
            if let Some(local) = self.local_name(file, name, is_local) {
                (local, PathOrigin::Local)
            } else {
                (Cow::Borrowed(name), PathOrigin::Host)
            }
        };
    }

    fn private_local_name(&self, file: u32, name: &str) -> Option<Cow<'static, str>> {
        let source = self.source(file).filter(|_| self.native && file != 0)?;
        let projection = source.native.as_ref()?;
        let activation = projection.activation.and_then(|span| {
            self.declarations
                .iter()
                .find(|node| node.span == span && node.tag == "theme")
        });
        let activation = activation.and_then(|theme| {
            Some((
                self.source(theme.span.file_id)?.uri.as_str(),
                self.qualified(theme).ok()?,
            ))
        });
        Some(Cow::Owned(format!(
            "@local:{:?}:{:?}:{activation:?}::{name}",
            source.uri.as_str(),
            source.namespace
        )))
    }

    pub(crate) fn local_name<'a>(
        &self,
        file: u32,
        name: &'a str,
        exists: impl Fn(&str) -> bool,
    ) -> Option<Cow<'a, str>> {
        self.private_local_name(file, name)
            .filter(|private| exists(private))
            .or_else(|| {
                let qualified = self.canonical_name(file, name);
                exists(&qualified).then_some(qualified)
            })
    }

    /// Stable owner name for instance-local state. Imported private templates include
    /// their source URI because several files may declare the same private name.
    pub fn template_owner<'a>(&self, template: &'a BlueprintNode) -> Option<Cow<'a, str>> {
        if template.tag != "template" {
            return None;
        }
        let name = self.qualified(template).ok()?;
        match self.source(template.span.file_id) {
            Some(source) if !template.exported && source.file_id != 0 => {
                Some(Cow::Owned(format!("{}#{name}", source.uri)))
            }
            _ => Some(name),
        }
    }

    pub(crate) fn attach_error_source(&self, error: BlueprintError) -> BlueprintError {
        if error.diagnostics.is_empty()
            && let Some(source) = self.source_snapshots.get(error.span.file_id as usize)
        {
            return error.with_source(Arc::clone(source));
        }
        error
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
    pub fn parse_blueprint_with_file_id(source: &str, file_id: u32) -> Parsed<UiBlueprint> =
        crate::parse_native_blueprint_with_file_id(source, file_id);
}

pub(crate) fn parse_blueprint_document(
    source: &str,
    file_id: u32,
    snapshot: Option<&Arc<SourceSnapshot>>,
) -> Parsed<UiBlueprint> {
    let (nodes, errors) = syntax::parse(source);
    let mut context = ParseContext {
        file_id,
        source,
        snapshot: snapshot.cloned(),
        diagnostics: Vec::new(),
    };
    for error in errors {
        context.report(invalid(context.span(&error.span), error.message), None);
    }
    let declarations = context.nodes(&nodes, File, "");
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
            control: None,
        })
    }
}

const DECLARATIONS: &[&str] = &[
    "action",
    "computed",
    "extern",
    "export",
    "import",
    "key-context",
    "keyframes",
    "keymap",
    "layer",
    "state",
    "style",
    "template",
    "theme",
    "tokens",
];

struct ParseContext<'a> {
    file_id: u32,
    source: &'a str,
    snapshot: Option<Arc<SourceSnapshot>>,
    diagnostics: Vec<Diagnostic>,
}

impl ParseContext<'_> {
    fn span(&self, range: &std::ops::Range<usize>) -> SourceSpan {
        source_span(self.file_id, range.start, range.len())
    }

    fn nodes(
        &mut self,
        nodes: &[RawNode<'_>],
        scope: Scope,
        style_target: &str,
    ) -> Vec<BlueprintNode> {
        nodes
            .iter()
            .filter_map(|node| match parse_node(self, node, scope, style_target) {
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
        let snapshot = self
            .snapshot
            .get_or_insert_with(|| Arc::new(SourceSnapshot::anonymous(self.source)));
        self.diagnostics.push(Diagnostic::new(
            Arc::clone(snapshot),
            error.span,
            error.message,
            suggestion,
        ));
    }
}

fn closest_declaration(name: &str) -> Option<SmolStr> {
    if !name.is_ascii() || name.len() > 16 {
        return None;
    }
    DECLARATIONS
        .iter()
        .filter_map(|&word| {
            let mut row = [0; "key-context".len() + 1];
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
    Scope { File, Theme, Layer, Template, Tokens, Style, Handler, Keys },
    Input { Name, Uri, Code, Value },
}

const LOOP_INPUTS: &str = "`for` requires `item`, `key` and `in`";
fn syntax(scope: Scope, tag: &str) -> Option<(&'static [Input], Option<Scope>)> {
    Some(match (scope, tag) {
        (File, "extern") => (&[Name, Name], None),
        (File | Theme, "import") => (&[Uri], None),
        (File, "theme") => (&[Name], Some(Theme)),
        (File | Theme, "layer") => (&[Name], None),
        (File, "template") => (&[Name], Some(Template)),
        (File | Theme | Layer, "style") | (File, "keyframes") => (&[Name], Some(Style)),
        (File | Theme | Template, "tokens") => (&[], Some(Tokens)),
        (File | Template, "state") => (&[Name, Value], None),
        (File | Template, "computed") | (Template, "provide") => (&[Name, Code], None),
        (Template, "consume") => (&[Name], None),
        (File, "keymap" | "key-context") | (Keys, "keymap" | "key-context") => (&[], Some(Keys)),
        (Template, "on") => (&[Name], Some(Handler)),
        (Handler, "set") => (&[Name, Code], None),
        (Handler, "emit") => (&[Value], None),
        (Handler, _) => return None,
        (Template, "if" | "else-if") => (&[Code], Some(Template)),
        (Template, "for" | "else") => (&[], Some(Template)),
        (Template, "param") => (&[Name], None),
        (File, "action") | (Template, "use" | "slot") => (&[Name], None),
        (File | Layer, _) => return None,
        (Tokens | Theme, _) => (&[Value], None),
        _ => (&[], None),
    })
}
fn parse_node(
    context: &mut ParseContext<'_>,
    raw: &RawNode<'_>,
    scope: Scope,
    style_target: &str,
) -> Parsed<BlueprintNode> {
    let span = context.span(&raw.span);
    let exported = raw.name == "export";
    let (tag, raw_entries) = if exported {
        let Some((
            RawEntry {
                name: None,
                annotation: None,
                value,
                ..
            },
            rest,
        )) = raw.entries.split_first()
        else {
            return fail(span, "expected `export style` or `export template`");
        };
        match (&value.kind, scope) {
            (RawKind::String(tag), File | Theme | Layer) if tag == "style" => (tag.as_ref(), rest),
            (RawKind::String(tag), File) if tag == "template" => (tag.as_ref(), rest),
            _ => return fail(span, "expected `export style` or `export template`"),
        }
    } else {
        (raw.name.as_ref(), raw.entries.as_slice())
    };
    let (signature, block) =
        syntax(scope, tag).ok_or_else(|| invalid(span, format!("unknown declaration `{tag}`")))?;
    let is_loop = scope == Template && tag == "for";
    let event_shorthand = scope == Template
        && tag == "on"
        && raw.children.is_none()
        && raw_entries.iter().all(|entry| entry.name.is_some());
    let property_tag = match scope {
        Template if !matches!(tag, "use" | "slot") => tag,
        Style => style_target,
        _ => "",
    };
    let motion = scope == Style
        && matches!(
            tag,
            "transition" | "animation" | "exit" | "layout-transition"
        );
    let has_named_duration = motion
        && raw
            .entries
            .iter()
            .any(|entry| entry.name.as_deref() == Some("duration"));
    let mut position = 0;
    let mut entries = SmallVec::<[BlueprintEntry; 6]>::new();
    let declared_kind =
        raw_entries
            .iter()
            .find_map(|entry| match (&entry.name, &entry.value.kind) {
                (Some(name), RawKind::String(kind)) if name == "type" => Some(kind.as_ref()),
                _ => None,
            });
    for entry in raw_entries {
        let span = context.span(&entry.span);
        let name = entry.name.as_deref();
        let role = match name {
            None if tag == "layer" && matches!(scope, File | Theme) => Name,
            None => signature.get(position).copied().unwrap_or(Value),
            Some("as") if tag == "import" && matches!(scope, File | Theme) => Name,
            Some("item" | "key") if is_loop => Name,
            Some("in") if is_loop => Code,
            Some("when") if scope == Template => Code,
            Some(name) if name.starts_with("bind:") => Code,
            _ => Value,
        };
        let field = name.unwrap_or(tag);
        let duration_position = usize::from(tag != "layout-transition");
        let duration = matches!(name, Some("duration" | "delay"))
            || name.is_none() && !has_named_duration && position == duration_position
            || scope == Template
                && name == Some("layout-transition")
                && !matches!(entry.value.kind, RawKind::Null);
        if (motion || scope == Template && name == Some("layout-transition")) && duration {
            span.ensure(
                duration_has_unit(entry),
                "motion durations require a quoted unit or (ms)/(s)",
            )?;
        }
        position += usize::from(name.is_none());
        let coerce = match (scope, edge_group(field)) {
            (_, _)
                if matches!(tag, "param" | "state")
                    && name.is_none()
                    && declared_kind.is_some() =>
            {
                declared_kind == Some("color")
            }
            (Template, _) => tag != "use" && name.is_some_and(typed_property),
            (File, _) if tag == "state" => false,
            (Style, Some(_)) => edges(field).is_some() || typed_property(field),
            _ => {
                PropSchema::lookup(tag, field).kind != PropType::Text
                    || signature == [Value] && name.is_none()
            }
        };
        let asset = matches!(scope, Template | Style)
            && property_kind(property_tag, field, &[]) == Some(PropType::Asset);
        let value = parse_value(entry, field, role, coerce, asset, span)?;
        if matches!(
            (tag, name),
            ("extern", Some("read-only"))
                | ("slot", Some("merge-props"))
                | ("param", Some("required"))
                | ("provide", Some("writable"))
        ) {
            span.ensure(matches!(value, Literal(V::Bool(_))), "expected a boolean")?;
        }
        if scope == Template && name == Some("commit") && !matches!(value, Binding(_)) {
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
    if scope == Template && tag == "icon" && position > 1 {
        combine_icon_path_arguments(&mut entries)?;
    }
    if matches!(scope, File | Theme) && tag == "layer" && raw.children.is_some() {
        span.ensure(position == 1, "a layer block requires one name")?;
    }
    if event_shorthand {
        return shorthand_event(entries, span);
    }
    if let Some(missing) = signature.get(position).filter(|_| tag != "slot") {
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
    let child_scope = block.unwrap_or(match (scope, tag) {
        (File | Theme, "layer") => Layer,
        (Template, _) => Template,
        _ => Style,
    });
    let child_style_target = if matches!(scope, File | Theme | Layer) && tag == "style" {
        entries
            .iter()
            .find(|entry| entry.name.is_none())
            .and_then(BlueprintEntry::as_str)
            .map(str::trim)
            .and_then(|selector| selector.split(['.', '#', ':', '[']).next())
            .filter(|&target| target != "*")
            .unwrap_or_default()
    } else {
        style_target
    };
    let has_block = raw.children.is_some();
    let children = raw.children.as_deref().map_or_else(Vec::new, |nodes| {
        context.nodes(nodes, child_scope, child_style_target)
    });
    let node = BlueprintNode {
        tag: tag.into(),
        entries: entries.into_iter().collect(),
        children,
        span,
        exported,
        has_block,
    };
    if is_loop {
        node.loop_inputs()?;
    }
    if scope == Template {
        node.validate_host_slot()?;
    }
    if matches!(tag, "provide" | "consume") {
        span.ensure(
            token_name(node.name()?)
                && !has_block
                && node.args().count() == signature.len()
                && node
                    .entries
                    .iter()
                    .all(|entry| match (tag, entry.name.as_deref()) {
                        (_, None) | ("provide", Some("writable")) => true,
                        ("consume", Some("as")) => entry.as_str().is_some_and(namespace_segment),
                        _ => false,
                    }),
            "invalid lexical context declaration",
        )?;
    }
    Ok(node)
}

fn shorthand_event(
    entries: SmallVec<[BlueprintEntry; 6]>,
    span: SourceSpan,
) -> Parsed<BlueprintNode> {
    let mut args = Vec::new();
    let mut event = None;
    for mut entry in entries {
        if entry.field() == "arg" {
            args.push(entry);
        } else if let Some(name) = entry.name.take().filter(|_| event.is_none()) {
            event = Some(BlueprintEntry {
                name: None,
                value: Literal(V::Str(name.into())),
                annotation: None,
                span: entry.span,
            });
            args.insert(0, entry);
        } else {
            return fail(entry.span, "expected one event action and optional `arg`");
        }
    }
    let name = need(event, span, "expected an event action")?;
    Ok(BlueprintNode {
        tag: "on".into(),
        entries: Arc::from([name]),
        children: vec![BlueprintNode {
            tag: "emit".into(),
            entries: args.into(),
            children: Vec::new(),
            span,
            exported: false,
            has_block: false,
        }],
        span,
        exported: false,
        has_block: true,
    })
}

fn combine_icon_path_arguments(entries: &mut SmallVec<[BlueprintEntry; 6]>) -> Parsed<()> {
    let is_path =
        |entry: &BlueprintEntry| entry.name.is_none() && entry.as_str() != Some("...rest");
    if entries
        .iter()
        .filter(|entry| is_path(entry))
        .take(2)
        .count()
        < 2
    {
        return Ok(());
    }
    let mut last = 0;
    let paths = entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| is_path(entry))
        .map(|(index, entry)| {
            last = index;
            match &entry.value {
                Literal(V::Str(path)) => Ok(V::Str(path.clone())),
                _ => fail(
                    entry.span,
                    "multiple icon path arguments require literal SVG paths",
                ),
            }
        })
        .collect::<Parsed<Vec<_>>>()?;
    entries[last].value = Literal(V::from(paths));
    let mut index = 0;
    entries.retain(|entry| {
        let keep = index == last || !is_path(entry);
        index += 1;
        keep
    });
    Ok(())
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
    fn parse_value(entry: &RawEntry<'_>, field: &str, role: Input, typed: bool, asset: bool, span: SourceSpan) -> Parsed<PropExpr> = {
        let raw = &entry.value.kind;
        let string = match raw { RawKind::String(text) => Some(text.as_ref()), _ => None };
        let is_quoted = entry.value.quoted;
        let unit = match entry.annotation.as_deref().unwrap_or_default() {
            "string" => {
                let text = string.filter(|_| is_quoted && role == Value);
                return need(text, span, "expected a quoted string").map(|text| Literal(V::Str(text.into())));
            }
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
        if unit == "x" {
            let multiplier = number().filter(|v| role == Value && *v >= 0.0 && (*v as f32).is_finite());
            return need(multiplier, span, "invalid multiplier").map(|v| Literal(V::Str(format!("{v}x").into())));
        }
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
            (Value, RawKind::Integer(int)) => i64::try_from(*int).map(V::I64).or_else(|_| u64::try_from(*int).map(V::U64)).map_err(|_| invalid(span, "integer outside supported range"))?,
            (Value, RawKind::Float(value)) => V::F64(*value),
            (Value, RawKind::Bool(value)) => V::Bool(*value),
            (Value, RawKind::Null) => V::Null,
            (Value, RawKind::String(text)) if !is_quoted && text.starts_with('$') => {
                if crate::expr::SelfMetric::parse(text).is_some() {
                    return Ok(Expression(text.as_ref().into()));
                }
                span.ensure(token_name(&text[1..]), "invalid token reference")?;
                return Ok(Token(text.as_ref().into()));
            }
            (Value, RawKind::String(text)) if text.contains(['{', '}']) => return Ok(Binding(text.as_ref().into())),
            (Value, RawKind::String(text)) if asset => return parse_asset(text, span),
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
        if matches!(text.len(), 7 | 9) { Color::from_hex(text) } else { None }
    };
}

impl UiBlueprint {
    /// Describes the whole document, treating `Main` as an independent entry point.
    pub fn extract_manifest(&self) -> Parsed<BlueprintManifest> {
        extract_manifest(self)
    }
}
accessors! {
    pub(crate) fn path_head(path: &str) -> &str = path.split_once('.').map_or(path, |(head, _)| head);
}
