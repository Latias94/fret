//! Lowered blueprints and source provenance for declarative `.fret` assets.

mod diagnostics;
mod source;
#[cfg(feature = "source")]
pub use crate::lowering::{
    StoryIdError, parse_blueprint, parse_blueprint_document, parse_blueprint_with_file_id,
    parse_story_id,
};

pub use diagnostics::{BlueprintError, Diagnostic};
pub use source::{SourceSnapshot, SourceStore};

/// Limits on authored input in the sandbox policy.
#[cfg(not(feature = "source"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParseLimits {
    /// Maximum size of a source file in bytes.
    pub max_bytes: u32,
    /// Maximum source nesting depth.
    pub max_depth: usize,
    /// Maximum diagnostics collected in a source parse.
    pub max_errors: usize,
}

#[cfg(not(feature = "source"))]
impl Default for ParseLimits {
    fn default() -> Self {
        Self {
            max_bytes: 8 * 1024 * 1024,
            max_depth: 128,
            max_errors: 128,
        }
    }
}

#[cfg(not(feature = "source"))]
pub(crate) fn value_name(name: &str) -> bool {
    name.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        && name.split('_').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        })
}

use crate::{
    asset::{
        AssetDependency, AssetRef, AssetUri, ImportDag, ModuleScope, PackageRoots, TokenLinks,
        Visibility,
    },
    expr::{LocalizationProfile, VectorChannel},
    macros::{accessors, data_records},
    schema::PropSchema,
    value::{PathOrigin, UiValue, is_asset_path, is_system_token, token_path},
};
#[cfg(feature = "source")]
use crate::{
    expr::{CompiledExpr as Expr, ExprOptions, ExprType, PathAccess, PathAccessError},
    patch::extract_manifest,
    value::PathId,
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
use smol_str::SmolStr;
use std::{borrow::Cow, sync::Arc};

#[derive(Serialize, Deserialize)]
#[serde(remote = "SourceSpan")]
pub(crate) struct SourceSpanWire {
    file_id: u32,
    start: usize,
    len: usize,
}

data_records! {
    /// One property or positional argument in the lowered blueprint.
    [Clone, PartialEq, Serialize, Deserialize] pub struct BlueprintEntry {
        /// Property name, or `None` for a positional argument.
        pub name: Option<SmolStr>,
        /// Lowered value or binding of the entry.
        pub value: PropExpr,
        /// Lowered annotation attached to the entry, when present.
        pub annotation: Option<SmolStr>,
        /// Location of the entry in its source module.
        #[serde(with = "SourceSpanWire")] pub span: SourceSpan,
    }
    /// A source declaration or element in the lowered blueprint tree.
    [Clone, Serialize, Deserialize] pub struct BlueprintNode {
        /// Lowered node tag or declaration kind.
        pub tag: SmolStr,
        /// Properties and positional arguments in source order.
        pub entries: Arc<[BlueprintEntry]>,
        /// Child nodes in source order.
        pub children: Vec<BlueprintNode>,
        /// Location of the node in its source module.
        #[serde(with = "SourceSpanWire")] pub span: SourceSpan,
        /// Whether the declaration is exported by its module.
        pub exported: bool,
        /// Whether the source supplied a block, including an empty block.
        pub has_block: bool,
    }
    /// Lowered declarations and their source provenance before mounting.
    [Clone, PartialEq, Default] pub struct UiBlueprint {
        /// Root declarations of the loaded module graph.
        pub declarations: Vec<BlueprintNode>,
        /// Resolved source dependencies in blueprint file order.
        pub dependencies: Vec<AssetDependency>,
        /// Exact asset snapshots indexed by the file IDs of this load's source projections.
        pub source_snapshots: Vec<Arc<SourceSnapshot>>,
        /// Package boundaries used when resolving assets in this source.
        pub package_roots: PackageRoots,
        /// Host-supplied localization profiles indexed by the declaring file's projection ID.
        pub localization: FxHashMap<u32, Arc<LocalizationProfile>>,
        pub(crate) module_scopes: Arc<[ModuleScope]>,
        pub(crate) import_dag: Arc<ImportDag>,
        pub(crate) token_links: Arc<TokenLinks>,
        #[cfg(feature = "source")]
        pub(crate) load_config: crate::asset::LoadProvenance,
    }
    /// A declared capability or dependency with its source provenance.
    [Clone, PartialEq, Eq] pub struct ManifestEntry {
        /// Canonical name of the dependency or exposed symbol.
        pub name: SmolStr,
        /// Source location that introduced the name.
        pub span: SourceSpan,
        /// A component access to `name`, the canonical base path.
        pub channel: Option<VectorChannel>,
        /// A declaration owned by a template instance.
        pub instance_local: bool,
        /// The declaring `state` node for an instance-local access, even when forwarded through a parameter or slot.
        pub local_declaration: Option<SourceSpan>,
    }
    /// Static summary of a blueprint's external interactions and entry points.
    [Clone, PartialEq, Eq, Default] pub struct BlueprintManifest {
        /// Host paths the module may read.
        pub read_paths: Vec<ManifestEntry>,
        /// Host paths the module may propose edits to.
        pub write_paths: Vec<ManifestEntry>,
        /// Application actions the module may emit.
        pub actions: Vec<ManifestEntry>,
        /// Templates available to mount.
        pub templates: Vec<ManifestEntry>,
        /// Asset references required by the module.
        pub assets: Vec<ManifestEntry>,
        /// Host seat roles declared by reachable templates and retained sites.
        pub input_roles: Vec<ManifestEntry>,
    }
    /// Lowered value or binding of an authored entry.
    [Clone, PartialEq, Serialize, Deserialize] pub enum PropExpr {
        /// A fixed runtime value.
        Literal(UiValue),
        /// A writable path supplied by the author.
        WriteTarget(SmolStr),
        /// A token reference resolved in the source scope.
        Token(SmolStr),
        /// An asset reference resolved against the source module.
        Asset(AssetRef),
        /// An expression to be evaluated by the binding runtime.
        Expression(SmolStr),
    }
}

impl PartialEq for BlueprintNode {
    fn eq(&self, other: &Self) -> bool {
        let mut pending = smallvec::SmallVec::<[_; 8]>::new();
        pending.push((self, other));
        while let Some((left, right)) = pending.pop() {
            if left.tag != right.tag
                || left.entries != right.entries
                || left.span != right.span
                || left.exported != right.exported
                || left.has_block != right.has_block
                || left.children.len() != right.children.len()
            {
                return false;
            }
            pending.extend(left.children.iter().zip(&right.children).rev());
        }
        true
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
        /// Returns the spelling of a fixed string or asset reference.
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
    #[cfg(feature = "source")]
    pub(crate) fn compile_with_options(
        &self,
        mut resolve: impl FnMut(&str) -> Result<PathAccess<PathId>, PathAccessError>,
        declared_type: impl FnMut(&str) -> Option<ExprType>,
        options: ExprOptions<'_>,
        match_domain: impl FnMut(&fret_syntax::SyntaxNode) -> Option<crate::expr::MatchDomain>,
    ) -> Parsed<Option<Expr>> {
        let expr = match &self.value {
            Literal(_) | Asset(_) => return Ok(None),
            WriteTarget(code) => {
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
            Expression(code) => Expr::compile_expr_with_match_domains(
                code,
                resolve,
                declared_type,
                options,
                match_domain,
            ),
            Token(token) => {
                return resolve(token)
                    .map(Expr::from_path_access)
                    .map(Some)
                    .map_err(|error| invalid(self.span, error.to_string()));
            }
        };
        expr.map(Some).map_err(|error| {
            let span = if matches!(self.value, Expression(_)) {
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
    pub(crate) fn call_root_property(entry: &BlueprintEntry) -> bool =
        entry.annotation.as_deref() == Some("@call-root");
    pub(crate) fn use_argument(entry: &BlueprintEntry) -> Option<&str> = entry.name.as_deref()
        .filter(|name| !call_root_property(entry) && !name.starts_with('@') && !matches!(*name, "id" | "key" | "theme" | "fallback" | "when"));
}

pub(crate) fn parameter_name(argument: &str) -> &str {
    argument.strip_prefix("bind:").unwrap_or(argument)
}

impl BlueprintNode {
    accessors! {
        /// Source declaration visibility, including the package cap on a re-export.
        pub fn visibility(&self) -> Visibility = if !self.exported {
            Visibility::Private
        } else if self.flag("@export-package") {
            Visibility::Package
        } else {
            Visibility::Public
        };
        /// Returns the last authored entry with this property name.
        pub fn prop(&self, name: &str) -> Option<&BlueprintEntry> =
            self.entries.iter().rfind(|entry| entry.name.as_deref() == Some(name));
        /// Returns the positional argument at the supplied zero-based index.
        pub fn arg(&self, index: usize) -> Option<&BlueprintEntry> = self.args().nth(index);
        pub(crate) fn args(&self) -> impl Iterator<Item = &BlueprintEntry> =
            self.entries.iter().filter(|entry| entry.name.is_none());
        pub(crate) fn text(&self, name: &str) -> Option<&str> = self.prop(name)?.as_str();
        pub(crate) fn authored_id(&self) -> Option<&str> = match self.tag.as_str() {
            "render-slot" | "host_slot" => self.text("@handle"),
            _ => self.text("@handle").or_else(|| self.text("id")),
        };
        pub(crate) fn key(&self) -> Option<&str> = if self.tag == "host_slot" {
            self.host_slot_key()
        } else {
            self.text("@site-key").or_else(|| self.text("key").filter(|_| self.tag != "for")).or_else(|| self.authored_id())
        };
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
            need(inputs(), self.span, "`for` requires an item, key and source")
        };
    }

    /// Returns the public attachment key of a `host_slot` with a non-empty string literal key.
    pub fn host_slot_key(&self) -> Option<&str> {
        if self.tag == "host_slot"
            && let PropExpr::Literal(UiValue::Str(key)) = &self.prop("key")?.value
            && !key.is_empty()
        {
            Some(key)
        } else {
            None
        }
    }

    pub(crate) fn validate_host_slot(&self) -> Parsed<()> {
        if self.tag != "host_slot" {
            return Ok(());
        }
        let binding = self.prop("bind:key");
        binding
            .or_else(|| self.prop("key"))
            .map_or(self.span, |entry| entry.span)
            .ensure(
                binding.is_none() && self.host_slot_key().is_some(),
                "`host_slot` requires a non-empty literal `key`",
            )?;
        if let Some(id) = self.prop("id").or_else(|| self.prop("bind:id")) {
            return fail(
                id.span,
                "`host_slot` uses `key` for attachment identity. Remove `id`",
            );
        }
        Ok(())
    }
}
impl UiBlueprint {
    /// Supplies localization options for a source file or one of its projections.
    pub fn with_localization(mut self, file_id: u32, profile: LocalizationProfile) -> Self {
        self.localization.insert(file_id, Arc::new(profile));
        self
    }

    accessors! {
        /// Iterates over top-level declarations of the given kind.
        pub fn declarations(&self, tag: &str) -> impl Iterator<Item = &BlueprintNode> =
            self.declarations.iter().filter(move |node| node.tag == tag);
        fn source(&self, file: u32) -> Option<&AssetDependency> =
            self.dependencies.get(file as usize).filter(|dep| dep.file_id == file);
        /// Returns the exact revision for a span from this loaded blueprint.
        pub fn source_snapshot(&self, file_id: u32) -> Option<&SourceSnapshot> =
            self.source_snapshots.get(file_id as usize).map(Arc::as_ref);
        /// Returns the import namespace of the indicated source projection.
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
        /// Returns the canonical `DataStore` path for a linked token, or the qualified spelling.
        pub fn canonical_token<'a>(&self, file_id: u32, token: &'a str) -> Cow<'a, str> =
            self.token_reference(file_id, token).map(|path| Cow::Owned(path.into_owned()))
                .unwrap_or_else(|| self.qualified_token(file_id, token));
        pub(crate) fn qualified_token<'a>(&self, file_id: u32, token: &'a str) -> Cow<'a, str> = token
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
        let source = self.source(file).filter(|_| file != 0)?;
        let projection = &source.projection;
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
}

accessors! {
    pub(crate) fn commit_policy(text: &str) -> Option<CommitPolicy> = match text {
        "change" => Some(CommitPolicy::Change),
        "blur" => Some(CommitPolicy::Blur),
        "enter" => Some(CommitPolicy::Enter),
        _ => None,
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
    #[cfg(feature = "source")]
    pub fn extract_manifest(&self) -> Parsed<BlueprintManifest> {
        self.extract_manifest_with_tags(&[])
    }

    /// Describes the whole document using the types and event contracts from the supplied tags.
    #[cfg(feature = "source")]
    pub fn extract_manifest_with_tags(
        &self,
        tags: &[crate::patch::CustomTagSpec],
    ) -> Parsed<BlueprintManifest> {
        extract_manifest(self, tags).map_err(|error| self.attach_error_source(error))
    }
}
accessors! {
    pub(crate) fn path_head(path: &str) -> &str = path.split_once('.').map_or(path, |(head, _)| head);
}
