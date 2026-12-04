use std::sync::Arc;

use fret_core::text::TextEditConfig;
use fret_core::{NodeId, TreeId, WriteBinding};
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;
use smol_str::{SmolStr, format_smolstr};

use super::configuration::{EventConfig, configuration_link};
use super::events::{self, Handler, Operation};
use super::instances::{Definition, InstanceId, InstanceKey, Instances};
use super::manifest::ManifestBody;
use super::semantics::{SemanticProperty, VisualLink};
use super::style::{
    Rule, RuntimeAttrs, StyleRules, Theme, coerce_kind, layer_order, parse_literal, prop_name,
    selector_state, valid_authored_value, validate_authored_property, validate_render_slot_id,
};
use super::text_config;
use super::theme_scope::{ThemeLinks, ThemeScope, ThemeTokens, inline_token};
use super::{
    CompiledModule, CustomTagSpec, Desired, ExprMode, Identity, MountedNode, NodeStyleState,
    Property, PropertyValue, Template, WriteBindings, canonical_property, is_flow,
};
use crate::asset::binding_path;
use crate::blueprint::{
    BlueprintEntry as Entry, BlueprintManifest, BlueprintNode as Node, Parsed as Result, PropExpr,
    SourceSpan as Span, SpanCheck, UiBlueprint, commit_policy, fail, invalid, parameter_name,
    path_head, typed_property, use_argument,
};
use crate::expr::{CompiledExpr as Expr, NativeExprOptions, NativeValueType, PathAccess};
use crate::macros::accessors;
use crate::motion;
use crate::motion::Effect;
use crate::sandbox::{Checked, Sandbox, SandboxLimit, SandboxLimits};
use crate::schema::{PropSchema, PropType, edge_targets};
use crate::store::{BindingExpr, Computed, DataStore, Definitions, Extern, LocalKind};
use crate::value::{
    MountId, PathId, PathOrigin, PathPrivacy, UiValue, ValueKey, ValueKind, is_system_token,
    row_field, row_key, token_path,
};
use PropExpr::{Asset, Binding, Expression, Literal, Localize, Token};
use UiValue::{Bool, List, Null};

mod slot_output;
pub(super) mod value_outputs;
mod virtual_loop;

type TagSpec = Option<CustomTagSpec>;

#[derive(Clone, Default)]
struct CompileScope<'a> {
    template_depth: Option<usize>,
    validate: bool,
    locals: SmallVec<[&'a str; 4]>,
    kinds: FxHashMap<&'a str, ValueKind>,
    nullable: FxHashSet<&'a str>,
    loops: SmallVec<[(&'a str, &'a Node); 2]>,
}

pub(crate) fn extract_manifest(source: &UiBlueprint) -> Result<BlueprintManifest> {
    let mut linked = source.clone();
    let native_types = if source.native {
        crate::native::types::link(&mut linked, &[])?
    } else {
        Arc::default()
    };
    let source = &linked;
    let mut program = CompiledModule {
        native_types,
        source: Arc::new(source.clone()),
        ..Default::default()
    };
    program.index_declarations(source, false)?;
    for (index, node) in source.declarations.iter().enumerate() {
        if node.tag == "template" {
            program.compile_body(source, &node.children, index, 1, false)?;
        } else {
            program.compile_declaration(source, node, index, false)?;
        }
    }
    Ok(program.document_manifest())
}

impl Node {
    fn text_selectable(&self) -> Result<bool> {
        if self.tag != "text" {
            return Ok(false);
        }
        let mut selectable = false;
        for entry in self.entries.iter() {
            match (entry.field(), &entry.value) {
                ("selectable", Literal(Bool(value))) => selectable = *value,
                ("selectable" | "bind:selectable", _) => {
                    return fail(entry.span, "`selectable` requires a literal boolean");
                }
                _ => {}
            }
        }
        Ok(selectable)
    }

    fn text_edit_config(&self) -> Result<Option<TextEditConfig>> {
        text_config::read(self)
    }
}

impl CompiledModule {
    fn index_declarations(&mut self, source: &UiBlueprint, validate: bool) -> Result<()> {
        self.index_visibility(source)?;
        self.manifest
            .bodies
            .reserve_exact(source.declarations.len());
        for (index, node) in source.declarations.iter().enumerate() {
            if source.native
                && node.tag == "extern"
                && let Some(alias) = &node.require_arg(0)?.annotation
            {
                let old = self
                    .native_externs
                    .insert((node.span.file_id, alias.clone()), node.name()?.into());
                node.span.ensure(old.is_none(), "duplicate extern alias")?;
            }
            if matches!(node.tag.as_str(), "extern" | "state" | "computed") {
                let name = if node.tag == "extern" {
                    node.name()?.into()
                } else {
                    SmolStr::from(source.qualified(node)?)
                };
                let kind = if node.tag == "extern" {
                    node.arg(1)
                        .and_then(Entry::as_str)
                        .and_then(ValueKind::named)
                } else {
                    declaration_kind(node)
                };
                self.path_kinds
                    .insert(name, kind.unwrap_or(ValueKind::Null));
            }
            let template = if node.tag == "template" {
                let authored = node.name()?;
                let file = node.span.file_id;
                let name = if node.exported || file == 0 || source.dependencies.is_empty() {
                    SmolStr::from(source.qualified(node)?)
                } else {
                    format_smolstr!("@{file}::{authored}")
                };
                self.named_templates
                    .insert((file, authored.into()), name.clone());
                let previous = self.templates.insert(name.clone(), Template::Source(index));
                node.span
                    .ensure(!validate || previous.is_none(), "duplicate template")?;
                Some(source.qualified(node)?)
            } else {
                if matches!(node.tag.as_str(), "state" | "computed" | "out") {
                    let unique = self.local.insert(source.qualified(node)?.as_ref().into());
                    node.span.ensure(
                        !validate || unique && !token_path(node.name()?),
                        "duplicate or reserved declaration",
                    )?;
                }
                None
            };
            self.manifest
                .declare(source, node, index, template.as_deref())?;
        }
        Ok(())
    }

    fn index_visibility(&mut self, source: &UiBlueprint) -> Result<()> {
        if source.native {
            self.visible = crate::asset::native_visibility(source);
            return Ok(());
        }
        let mut imports = vec![Vec::new(); source.dependencies.len()];
        let imports_in_themes = source
            .declarations("theme")
            .flat_map(|theme| theme.children.iter().filter(|node| node.tag == "import"));
        for node in source
            .declarations("import")
            .chain(imports_in_themes)
            .filter(|_| !source.native)
        {
            let file = node.span.file_id as usize;
            let Some(edges) = imports.get_mut(file) else {
                continue;
            };
            let uri = source.asset_uri(node.span, node.import_uri()?)?;
            let parent = source.namespace(node.span.file_id);
            let namespace = match node.text("as") {
                Some(alias) if !parent.is_empty() => format_smolstr!("{parent}::{alias}"),
                Some(alias) => alias.into(),
                None => parent.into(),
            };
            edges.extend(
                source
                    .dependencies
                    .iter()
                    .filter(|dep| dep.uri == uri && dep.namespace == namespace)
                    .map(|dep| dep.file_id),
            );
        }
        self.visible = (0..imports.len())
            .map(|file| {
                let mut visible = FxHashSet::default();
                let mut pending = imports[file].clone();
                while let Some(next) = pending.pop() {
                    if visible.insert(next) {
                        pending.extend(imports.get(next as usize).into_iter().flatten());
                    }
                }
                visible
            })
            .collect();
        Ok(())
    }

    pub(super) fn visible_from(&self, file: u32, definition: u32) -> bool {
        file == definition
            || self.visible.is_empty()
            || self
                .visible
                .get(file as usize)
                .is_some_and(|visible| visible.contains(&definition))
    }

    pub(super) fn template_name(&self, file: u32, reference: &str) -> SmolStr {
        let key = (file, SmolStr::new(reference));
        if let Some(name) = self.named_templates.get(&key) {
            return name.clone();
        }
        let name = self.source.canonical_name(file, reference);
        if let Some(index) = self.templates.get(name.as_ref()).and_then(Template::index) {
            let node = &self.source.declarations[index];
            if node.exported && self.visible_from(file, node.span.file_id) {
                return name.into();
            }
        }
        // An unresolved key can never select a private declaration from another file.
        format_smolstr!("@{file}::{reference}")
    }

    /// Whether the named template is callable as an entry from the root document.
    pub fn is_entry_template(&self, name: &str) -> bool {
        self.entry_template_name(name).is_some()
    }

    pub(super) fn entry_template_name(&self, name: &str) -> Option<&str> {
        let (name, template) = self.templates.get_key_value(name)?;
        let index = template.index()?;
        let node = &self.source.declarations[index];
        let file = node.span.file_id;
        (file == 0
            || self.source.dependencies.is_empty()
            || node.exported && self.visible_from(0, file))
        .then_some(name.as_str())
    }

    pub(super) fn scoped_entry_template_name(&self, file: u32, reference: &str) -> Option<&str> {
        if !reference.contains("::") {
            let qualified = self.source.canonical_name(file, reference);
            if qualified != reference
                && let Some(name) = self.entry_template_name(&qualified)
            {
                return Some(name);
            }
        }
        self.entry_template_name(reference)
    }

    pub(super) fn lower(
        mut source: Arc<UiBlueprint>,
        custom_tags: &[CustomTagSpec],
        sandbox: Option<Sandbox>,
    ) -> Checked<Self> {
        super::validation::validate_control_descriptors(custom_tags)?;
        let authored_source = source.native.then(|| source.clone());
        let native_types = if source.native {
            crate::native::types::link(Arc::make_mut(&mut source), custom_tags)?
        } else {
            Arc::default()
        };
        Self::lower_linked(
            source,
            authored_source,
            custom_tags,
            sandbox,
            Self {
                native_types,
                ..Self::default()
            },
        )
    }

    pub(super) fn lower_linked(
        source: Arc<UiBlueprint>,
        authored_source: Option<Arc<UiBlueprint>>,
        custom_tags: &[CustomTagSpec],
        sandbox: Option<Sandbox>,
        seed: Self,
    ) -> Checked<Self> {
        let keyframes = motion::keyframes(&source, sandbox.as_ref())?;
        let layers = layer_order(&source)?;
        let mut program = Self {
            source: source.clone(),
            authored_source,
            sandbox,
            custom_tags: custom_tags.to_vec(),
            ..seed
        };
        program.index_declarations(&source, true)?;
        if source.native {
            if let Some(sandbox) = &program.sandbox {
                sandbox.validate_source(
                    &source,
                    custom_tags,
                    Some(&|node| {
                        let name = program.template_name(node.span.file_id, &node.tag);
                        program.templates.contains_key(&name)
                    }),
                )?;
            }
            program.attachments = super::attachments::Topology::compile(&program)?;
            program.native_parts = super::parts::PublicParts::compile(&program)?;
            program.attached_styles = super::style::AttachedStyles::compile(&program, &keyframes)?;
            for template in source.declarations("template") {
                let name = template.name()?;
                template.span.ensure(
                    crate::schema::builtin_tag(name).is_none()
                        && program.custom_tag(name).is_none(),
                    "template conflicts with a registered tag",
                )?;
            }
        }
        for (index, node) in source.declarations.iter().enumerate() {
            if node.tag == "template" {
                continue;
            }
            program.compile_declaration(&source, node, index, true)?;
            let qualify = || source.qualified(node).map(SmolStr::from);
            match node.tag.as_str() {
                "layer" | "style" | "tokens" => {
                    program
                        .base
                        .add(&source, node, &keyframes, custom_tags, &layers)?
                }
                "theme" => {
                    let name = qualify()?;
                    program.register_system_theme(&name, node)?;
                    let target = program.themes.entry(name).or_default();
                    for child in node.children.iter().filter(|child| child.tag != "import") {
                        target.add(&source, child, &keyframes, custom_tags, &layers)?;
                    }
                }
                "state" | "computed" => {
                    let path = qualify()?;
                    let computed = node.tag == "computed";
                    let entry = node.require_arg(1)?;
                    let is_expr = !matches!(entry.value, Literal(_) | Asset(_));
                    entry.span.ensure(
                        source.native || !computed || is_expr,
                        "expected a computed expression",
                    )?;
                    program.definitions.push(Definition {
                        name: path,
                        entry: entry.clone(),
                        computed,
                        kind: authored_kind(node),
                        linked: program.native_types.get(node.span),
                    });
                }
                "extern" => {
                    let entry = node.require_arg(1)?;
                    let kind = if source.native && entry.as_str() == Some("any") {
                        ValueKind::Null
                    } else if source.native && entry.as_str() == Some("action") {
                        ValueKind::Str
                    } else {
                        entry.need(
                            entry.as_str().and_then(ValueKind::named),
                            "unknown extern value kind",
                        )?
                    };
                    let access = node.prop("read-only").map(|entry| &entry.value);
                    let contract = Extern {
                        kind,
                        read_only: matches!(access, Some(Literal(Bool(true)))),
                        secret: source.native && node.prop("@secret").is_some(),
                        codec: source
                            .native
                            .then(|| node.text("@codec"))
                            .flatten()
                            .and_then(crate::action_wire::NativeCodec::named),
                        nullable: source.native && node.prop("@nullable").is_some(),
                        linked: program.native_types.get(node.span),
                    };
                    let previous = program.externs.get(node.name()?);
                    node.span.ensure(
                        previous.is_none_or(|(old, _)| *old == contract),
                        "conflicting extern declarations",
                    )?;
                    program
                        .externs
                        .insert(node.name()?.into(), (contract, node.span));
                }
                "action" => {
                    program.actions.insert(node.name()?.into());
                    if source.native {
                        let signature = crate::action_wire::NativeActionSignature::from_node(
                            node,
                            program.native_types.get(node.span),
                        )?;
                        match program.native_action_signatures.entry(node.name()?.into()) {
                            std::collections::hash_map::Entry::Occupied(old) => node.span.ensure(
                                *old.get() == signature,
                                "incompatible signatures for the same host action",
                            )?,
                            std::collections::hash_map::Entry::Vacant(slot) => {
                                slot.insert(signature);
                            }
                        }
                    }
                }
                "keymap" | "key-context" => {
                    program.keymaps.extend(super::keymap::parse_keymap(node)?)
                }
                "import" | "keyframes" | "@enum" | "@struct" | "@style-facts" => {}
                _ => return Err(invalid(node.span, "unknown top-level declaration").into()),
            }
        }
        if source.native {
            let mut base = std::mem::take(&mut program.base);
            let mut themes = std::mem::take(&mut program.themes);
            for theme in std::iter::once(&mut base).chain(themes.values_mut()) {
                theme.sheet.bind_endpoints(&program)?;
            }
            program.base = base;
            program.themes = themes;
        }
        let sheets = std::iter::once(&program.base).chain(program.themes.values());
        let mut attrs = FxHashSet::default();
        program
            .attached_styles
            .selector_facts(&mut attrs, &mut program.rtl_rules);
        for layer in sheets {
            layer.sheet.selector_attrs(&mut attrs);
            program.rtl_rules |= layer.sheet.uses_rtl();
            program.style_anchors |= layer
                .sheet
                .rules
                .iter()
                .any(|rule| rule.properties.iter().any(|(node, _)| node.tag == "anchor"));
        }
        program.selector_attrs = Arc::new(attrs);
        let names: Vec<_> = program.templates.keys().cloned().collect();
        for name in &names {
            program.compile_template(name, Span::default(), 1)?;
        }
        program.compile_virtual_sites()?;
        program.sites = super::instances::AuthoredSites::compile(&program);
        program.choreography = super::choreography::Compiled::link(&program, &keyframes)?;
        super::validation::validate_source(&program, &source)?;
        program
            .manifest
            .check_contexts(program.templates.get("Main").and_then(Template::index))?;
        Ok(program)
    }

    pub(super) fn expression_key(entry: &Entry) -> Option<(ExprMode, &SmolStr)> {
        Some(match &entry.value {
            Expression(text) if entry.field().starts_with("bind:") => (ExprMode::Target, text),
            Expression(text) => (ExprMode::Code, text),
            Binding(text) => (ExprMode::Text, text),
            Localize(text) => (ExprMode::Localize, text),
            PropExpr::NativeExpression(text) => (ExprMode::Native, text),
            _ => return None,
        })
    }

    pub(crate) fn expression(&self, entry: &Entry) -> Option<&Expr> {
        let (mode, text) = Self::expression_key(entry)?;
        self.expressions.get(&(mode, text.clone(), entry.span))
    }

    pub(super) fn is_parameter_reference(&self, entry: &Entry, name: &str) -> bool {
        self.expression(entry)
            .and_then(Expr::path_access)
            .is_some_and(|access| {
                access.channel.is_none() && self.symbols.resolve(access.base) == Some(name)
            })
    }

    fn effect_entry(&self, entry: &Entry) -> Result<Entry> {
        let mut output = entry.clone();
        if let Asset(reference) = &entry.value {
            output.value = Asset(self.source.asset_uri(entry.span, reference)?.into());
        }
        Ok(output)
    }

    fn compile_declaration(
        &mut self,
        source: &UiBlueprint,
        node: &Node,
        index: usize,
        validate: bool,
    ) -> Checked<()> {
        if !matches!(
            node.tag.as_str(),
            "import" | "@enum" | "@struct" | "@style-facts"
        ) {
            let mut body = std::mem::take(&mut self.manifest.bodies[index]);
            if matches!(node.tag.as_str(), "keymap" | "key-context") {
                for keymap in super::keymap::parse_keymap(node)? {
                    body.action(&keymap.command, keymap.command_span);
                }
                self.manifest.bodies[index] = body;
                return Ok(());
            }
            let mut scope = CompileScope {
                validate,
                ..CompileScope::default()
            };
            self.compile_node(source, node, &mut body, &mut scope, 1)?;
            self.manifest.bodies[index] = body;
        }
        Ok(())
    }

    fn compile_body(
        &mut self,
        source: &UiBlueprint,
        nodes: &[Node],
        index: usize,
        depth: usize,
        validate: bool,
    ) -> Checked<()> {
        if validate {
            let mut params = FxHashSet::default();
            for node in nodes.iter().filter(|node| node.tag == "param") {
                let name = node.name()?;
                node.span.ensure(
                    crate::blueprint::namespace_segment(name) && params.insert(name),
                    "invalid or duplicate template parameter",
                )?;
            }
            validate_flow_keys(nodes)?;
        }
        let mut body = std::mem::take(&mut self.manifest.bodies[index]);
        body.signature(nodes, nodes.iter().any(forwards_rest))?;
        let mut scope = CompileScope {
            template_depth: Some(depth),
            validate,
            ..CompileScope::default()
        };
        for node in nodes
            .iter()
            .filter(|node| matches!(node.tag.as_str(), "param" | "state" | "computed" | "out"))
        {
            let name = node.name()?;
            scope
                .kinds
                .insert(name, declaration_kind(node).unwrap_or(ValueKind::Null));
            if authored_kind(node).is_some_and(|kind| kind.nullable) {
                scope.nullable.insert(name);
            }
        }
        self.compile_children(source, &mut body, &mut scope, (nodes, depth), false)?;
        self.manifest.bodies[index] = body;
        Ok(())
    }

    fn compile_entry(&mut self, entry: &Entry, scope: &CompileScope<'_>) -> Checked<()> {
        self.compile_entry_for(entry, scope, false)
    }

    fn compile_entry_for(
        &mut self,
        entry: &Entry,
        scope: &CompileScope<'_>,
        rich_consumer: bool,
    ) -> Checked<()> {
        if let Token(name) = &entry.value {
            self.check_limit(SandboxLimit::ExprOps, 1, entry.span)?;
            self.symbols.intern(name);
        } else if let Some((mode, text)) = Self::expression_key(entry) {
            let key = (mode, text.clone(), entry.span);
            if !self.expressions.contains_key(&key) {
                entry.span.ensure(
                    !self.portable_expressions,
                    "missing verified expression program",
                )?;
                let source = &self.source;
                let local = &self.local;
                let path_kinds = &self.path_kinds;
                let extern_declarations = &self.externs;
                let file = entry.span.file_id;
                let known = |name: &str| {
                    let head = path_head(name);
                    if let Some((_, row)) = scope.loops.iter().rfind(|(item, _)| *item == head) {
                        let kind =
                            row.text("item-type")
                                .and_then(ValueKind::named)
                                .or_else(|| {
                                    row.entries
                                        .iter()
                                        .any(|entry| entry.field().starts_with("field:"))
                                        .then_some(ValueKind::Object)
                                })?;
                        let field = name.strip_prefix(head)?.trim_start_matches('.');
                        return super::validation::loop_path_kind(row, kind, field);
                    }
                    scope.kinds.get(name).copied().or_else(|| {
                        if let Some(name) = source.local_name(file, name, |key| local.contains(key))
                        {
                            return path_kinds.get(name.as_ref()).copied();
                        }
                        if source.native && local.contains(name) {
                            return extern_declarations
                                .get(name)
                                .map(|(contract, _)| contract.kind);
                        }
                        path_kinds.get(name).copied()
                    })
                };
                let mut prompt_actions = FxHashMap::default();
                let expr = if matches!(mode, ExprMode::Code | ExprMode::Target | ExprMode::Text)
                    && let Some(name) = text
                        .strip_prefix('{')
                        .and_then(|text| text.strip_suffix('}'))
                        .map(str::trim)
                    && name.starts_with(|ch: char| ch == '_' || ch.is_alphabetic())
                    && name.contains('-')
                    && scope.kinds.contains_key(name)
                {
                    Expr::Direct(self.symbols.intern(name))
                } else {
                    let externs = &self.native_externs;
                    let file = entry.span.file_id;
                    let lookup = |name: &str| externs.get(&(file, SmolStr::new(name)));
                    let declared = |name: &str| {
                        if let Some(kind) = scope.kinds.get(name) {
                            return (*kind != ValueKind::Null).then(|| {
                                NativeValueType::new(*kind, scope.nullable.contains(name))
                            });
                        }
                        if let Some((contract, _)) =
                            self.externs.get(lookup(name).map_or(name, SmolStr::as_str))
                        {
                            return Some(NativeValueType::new(contract.kind, contract.nullable));
                        }
                        if let Some(local) = self
                            .source
                            .local_name(file, name, |key| self.local.contains(key))
                            && let Some(definition) = self
                                .definitions
                                .iter()
                                .find(|definition| definition.name == local.as_ref())
                            && let Some(kind) = definition.kind
                        {
                            return Some(NativeValueType::new(kind.kind, kind.nullable));
                        }
                        known(name)
                            .filter(|kind| *kind != ValueKind::Null)
                            .map(|kind| NativeValueType::new(kind, false))
                    };
                    let mut options = NativeExprOptions {
                        localization: self.source.native_localization.get(&file).map(Arc::as_ref),
                        ..NativeExprOptions::default()
                    };
                    if let Some(sandbox) = &self.sandbox {
                        options.max_filter_items = sandbox.policy.limits.max_for_items;
                        options.max_filter_bytes = sandbox.policy.limits.max_string_bytes;
                    }
                    entry
                        .compile_with_native_options(
                            |path| {
                                if let Some(name) = path.strip_prefix("@prompt-action:") {
                                    if let Some(action) =
                                        source.declarations("action").find(|action| {
                                            action.span.file_id == file
                                                && action.arg(0).is_some_and(|id| {
                                                    id.annotation.as_deref().or_else(|| id.as_str())
                                                        == Some(name)
                                                })
                                        })
                                    {
                                        let id = self.symbols.intern(path);
                                        prompt_actions
                                            .insert(id, action.name().expect("indexed action"));
                                        return Ok(PathAccess::whole(id));
                                    }
                                    return Err(crate::expr::PathAccessError::InvalidPath);
                                }
                                if matches!(mode, ExprMode::Native)
                                    && (path.starts_with('@')
                                        || path.starts_with('&')
                                        || path.starts_with('$'))
                                {
                                    return Ok(PathAccess::whole(self.symbols.intern(path)));
                                }
                                Ok(PathAccess::resolve(path, |name| {
                                    known(name).or_else(|| {
                                        lookup(name).and_then(|canonical| known(canonical))
                                    })
                                })?
                                .map_base(|name| {
                                    self.symbols.intern(
                                        if known(name).is_some() || scope.locals.contains(&name) {
                                            name
                                        } else {
                                            lookup(name).map_or(name, SmolStr::as_str)
                                        },
                                    )
                                }))
                            },
                            declared,
                            options,
                            |scrutinee| self.native_types.match_domain(entry.span, scrutinee),
                        )?
                        .expect("expression syntax")
                };
                let expr = if prompt_actions.is_empty() {
                    expr
                } else {
                    expr.substitute(&mut |path| {
                        prompt_actions
                            .get(&path)
                            .map_or(Expr::Direct(path), |action| {
                                Expr::literal(UiValue::from(*action))
                            })
                    })
                };
                if self.sandbox.is_some() {
                    self.check_limit(SandboxLimit::ExprOps, expr.op_count(&mut |_| 1), entry.span)?;
                }
                self.expressions.insert(key.clone(), expr);
            }
            if !rich_consumer {
                let mut rich = false;
                self.expressions[&key].visit_localizations(|call| rich |= call.inline_count != 0);
                entry
                    .span
                    .ensure(!rich, "inline localization requires a rich_text consumer")?;
            }
        }
        Ok(())
    }

    pub(super) fn handle_template(&self, file: u32, handle: &str) -> Option<SmolStr> {
        let mut pending: Vec<_> = self
            .source
            .declarations("template")
            .filter(|node| node.span.file_id == file)
            .collect();
        let mut target = None;
        while let Some(node) = pending.pop() {
            pending.extend(&node.children);
            if node.tag == "use" && node.text("@handle") == Some(handle) {
                let name = self.template_name(file, node.name().ok()?);
                if target.replace(name).is_some() {
                    return None;
                }
            }
        }
        target
    }

    fn declared_path_kind(&self, file: u32, name: &str) -> Option<ValueKind> {
        let local = self
            .source
            .local_name(file, name, |key| self.local.contains(key));
        if let Some(local) = local {
            return self.path_kinds.get(local.as_ref()).copied();
        }
        if self.source.native && self.local.contains(name) {
            return self.externs.get(name).map(|(contract, _)| contract.kind);
        }
        self.path_kinds.get(name).copied()
    }

    fn compile_operations<'a>(
        &mut self,
        source: &UiBlueprint,
        body: &mut ManifestBody,
        scope: &mut CompileScope<'a>,
        operations: &'a [Node],
        writes: &mut FxHashSet<PathId>,
    ) -> Checked<()> {
        let local_count = scope.locals.len();
        for op in operations {
            let check_reads = |program: &Self, entry: &Entry, writes: &FxHashSet<_>| {
                entry.span.ensure(
                    program
                        .expression(entry)
                        .is_none_or(|expr| expr.dependencies().all(|path| !writes.contains(&path))),
                    "handler reads a host path after writing it",
                )
            };
            match op.tag.as_str() {
                "let" if source.native => {
                    let value = op.require_arg(1)?;
                    self.compile_entry(value, scope)?;
                    check_reads(self, value, writes)?;
                    body.entry(self, source, value, &scope.locals, None)?;
                    scope.locals.push(op.name()?);
                }
                "event-if" if source.native => {
                    let test = op.require_arg(0)?;
                    self.compile_entry(test, scope)?;
                    check_reads(self, test, writes)?;
                    body.entry(self, source, test, &scope.locals, None)?;
                    let original = writes.clone();
                    for branch in &op.children {
                        let mut selected = original.clone();
                        self.compile_operations(
                            source,
                            body,
                            scope,
                            &branch.children,
                            &mut selected,
                        )?;
                        writes.extend(selected);
                    }
                }
                "set" | "write-intent" => {
                    op.span.ensure(
                        op.children.is_empty() && op.entries.len() == 2,
                        "expected an event write target and value",
                    )?;
                    let target = events::target(op)?;
                    self.compile_entry(&target, scope)?;
                    let access = self.expression(&target).and_then(Expr::path_access);
                    let value = op.require_arg(1)?;
                    self.compile_entry(value, scope)?;
                    check_reads(self, value, writes)?;
                    if source.native
                        && let Some(access) = access
                    {
                        let name = self.symbols.resolve(access.base).unwrap_or_default();
                        let host = self.externs.contains_key(name);
                        let intent = op.tag == "write-intent";
                        op.span.ensure(
                            (!host || intent)
                                && (!intent
                                    || host
                                    || scope.kinds.contains_key(path_head(name))
                                    || scope.locals.contains(&path_head(name))),
                            "set requires a UI-local route and write_intent requires a host route",
                        )?;
                        if intent {
                            writes.insert(access.base);
                        }
                    }
                    body.set_target(self, source, &target, &scope.locals)?;
                    body.entry(self, source, value, &scope.locals, None)?;
                }
                "emit" => {
                    op.span.ensure(
                        op.children.is_empty()
                            && op.args().count() == 1
                            && op.entries.len() == 1 + usize::from(op.prop("arg").is_some()),
                        "emit takes an action and optional payload",
                    )?;
                    let action = op.require_arg(0)?;
                    if scope.validate
                        && !self.actions.is_empty()
                        && let Some(name) = action.as_str()
                    {
                        action
                            .span
                            .ensure(self.actions.contains(name), "action is not declared")?;
                    }
                    for entry in op.entries.iter() {
                        self.compile_entry(entry, scope)?;
                        check_reads(self, entry, writes)?;
                        body.entry(self, source, entry, &scope.locals, None)?;
                    }
                    if let Some(signature) = action
                        .as_str()
                        .and_then(|name| self.native_action_signatures.get(name))
                    {
                        let arg = op.prop("arg");
                        let accepts = |entry: &Entry| {
                            if let Some(literal) = super::validation::constant(self, entry) {
                                return signature.accepts(Some(&literal));
                            }
                            self.expression(entry)
                                .and_then(|expr| {
                                    expr.static_kind(|id| {
                                        let name = self.symbols.resolve(id)?;
                                        scope
                                            .kinds
                                            .get(name)
                                            .copied()
                                            .or_else(|| {
                                                if scope.locals.contains(&name) {
                                                    return None;
                                                }
                                                self.declared_path_kind(entry.span.file_id, name)
                                            })
                                            .filter(|kind| *kind != ValueKind::Null)
                                    })
                                })
                                .is_none_or(|kind| signature.accepts_kind(kind))
                        };
                        op.span.ensure(
                            signature.accepts_arity(arg.is_some()) && arg.is_none_or(accepts),
                            "action payload does not match its signature",
                        )?;
                    }
                    body.action_entry(self, source, action, &scope.locals)?;
                }
                _ => return Err(invalid(op.span, "invalid event operation").into()),
            }
        }
        scope.locals.truncate(local_count);
        Ok(())
    }

    fn compile_children<'a>(
        &mut self,
        source: &'a UiBlueprint,
        body: &mut ManifestBody,
        scope: &mut CompileScope<'a>,
        (nodes, depth): (&'a [Node], usize),
        implicit_slot: bool,
    ) -> Checked<()> {
        let count = scope.locals.len();
        let lexical = scope.template_depth.is_some();
        let template_root = scope.template_depth == Some(depth);
        let consumers = lexical && body.enter_consumers(nodes, &mut scope.locals, template_root)?;
        if lexical {
            for node in nodes.iter().filter(|node| node.tag == "provide") {
                if node.flag("writable") {
                    self.compile_entry(&writable_provider(node)?, scope)?;
                } else {
                    self.compile_entry(node.require_arg(1)?, scope)?;
                }
            }
        }
        let providers =
            lexical && body.enter_providers(self, source, nodes, &scope.locals, template_root)?;
        for node in nodes {
            if lexical && matches!(node.tag.as_str(), "provide" | "consume")
                || implicit_slot && (node.slot_input() || node.tag == "on")
            {
                continue;
            }
            self.compile_node(source, node, body, scope, depth)?;
            if source.native && node.tag == "let" {
                scope.locals.push(node.name()?);
            }
        }
        if providers {
            body.leave_action_scope();
        }
        if consumers {
            body.leave_action_scope();
        }
        scope.locals.truncate(count);
        Ok(())
    }

    fn compile_node<'a>(
        &mut self,
        source: &'a UiBlueprint,
        node: &'a Node,
        body: &mut ManifestBody,
        scope: &mut CompileScope<'a>,
        depth: usize,
    ) -> Checked<()> {
        self.check_limit(SandboxLimit::Depth, depth, node.span)?;
        if node.tag == "@choreography" {
            let entry = node.prop("observe").expect("lowered observation");
            self.compile_entry(entry, scope)?;
            body.entry(self, source, entry, &scope.locals, None)?;
            return Ok(body.choreography_assets(source, node)?);
        }
        if node.tag == "tokens" && scope.template_depth.is_some() {
            for token in &node.children {
                inline_token(source, token)?;
                let entry = token.require_arg(0)?;
                self.compile_entry(entry, scope)?;
                body.entry(self, source, entry, &scope.locals, None)?;
            }
            return Ok(());
        }
        if node.tag == "on" && scope.template_depth.is_some() {
            let limits = self
                .sandbox
                .as_ref()
                .map_or_else(SandboxLimits::default, |sandbox| sandbox.policy.limits);
            fn operation_count(nodes: &[Node]) -> usize {
                nodes
                    .iter()
                    .map(|node| 1 + operation_count(&node.children))
                    .sum()
            }
            limits.check(
                SandboxLimit::EventOps,
                operation_count(&node.children),
                node.span,
            )?;
            node.span.ensure(
                node.entries.len()
                    == 1 + usize::from(source.native && node.flag("@pack-event"))
                        + usize::from(source.native && node.prop("@event-binder").is_some())
                    && !node.name()?.is_empty(),
                "expected one event name",
            )?;
            let mut handler = scope.clone();
            if let Some(binder) = node.text("@event-binder") {
                handler.locals.push(binder);
                if let Some(ty) = self.native_types.get(node.span) {
                    let (kind, nullable) = ty.storage();
                    if let Some(kind) = kind {
                        handler.kinds.insert(binder, kind);
                    }
                    if nullable {
                        handler.nullable.insert(binder);
                    }
                }
            }
            return self.compile_operations(
                source,
                body,
                &mut handler,
                &node.children,
                &mut FxHashSet::default(),
            );
        }
        let parameter = if scope.template_depth == Some(depth) {
            body.parameter_node(node)
        } else {
            None
        };
        self.anchors |= scope.template_depth.is_some() && node.prop("anchor").is_some();
        for entry in &*node.entries {
            self.compile_entry_for(
                entry,
                scope,
                source.native && node.tag == "rich_text" && entry.field() == "value",
            )?;
        }
        body.node_entries(
            self,
            source,
            node,
            &scope.locals,
            parameter,
            scope.template_depth.is_some(),
        )?;
        if scope.template_depth.is_some() {
            if node.tag == "use" {
                let reference = node.name()?;
                let callee = self.template_name(node.span.file_id, reference);
                if scope.validate {
                    node.span.ensure(
                        self.templates.contains_key(&callee),
                        "unknown or private template",
                    )?;
                    self.compile_template(&callee, node.require_arg(0)?.span, depth + 1)?;
                }
                let call = body.call(self, source, &callee, node, &scope.locals)?;
                let mut slot_exports = FxHashMap::<&str, SmallVec<[&str; 4]>>::default();
                if let Some(Template::Source(index) | Template::Compiled(index)) =
                    self.templates.get(&callee)
                {
                    let mut pending: SmallVec<[_; 8]> =
                        source.declarations[*index].children.iter().collect();
                    while let Some(part) = pending.pop() {
                        if part.tag == "slot" {
                            slot_exports
                                .entry(part.name()?)
                                .or_default()
                                .extend(slot_arguments(part).filter_map(use_argument));
                        } else if part.tag == "use" {
                            for child in &part.children {
                                if child.slot_input() {
                                    pending.extend(&child.children);
                                } else {
                                    pending.push(child);
                                }
                            }
                            continue;
                        } else if part.tag == "tokens" {
                            continue;
                        }
                        pending.extend(&part.children);
                    }
                }
                if scope.validate {
                    self.validate_element(node)?;
                    validate_flow_keys(&node.children)?;
                }
                let mut implicit = false;
                for child in &node.children {
                    if child.tag == "on" {
                        self.compile_node(source, child, body, scope, depth + 1)?;
                        continue;
                    }
                    let named = child.slot_input();
                    if !named && std::mem::replace(&mut implicit, true) {
                        continue;
                    }
                    let local_count = scope.locals.len();
                    let slot = if named { child.name()? } else { "default" };
                    if let Some(exports) = slot_exports.get(slot) {
                        scope.locals.extend(
                            exports
                                .iter()
                                .map(|name| slot_alias(named.then_some(child), name)),
                        );
                    }
                    body.project_actions(call, slot, local_count..scope.locals.len(), named);
                    if named {
                        self.compile_node(source, child, body, scope, depth + 1)?;
                    } else {
                        self.compile_children(
                            source,
                            body,
                            scope,
                            (&node.children, depth + 1),
                            true,
                        )?;
                    }
                    body.leave_action_scope();
                    scope.locals.truncate(local_count);
                }
                return Ok(());
            }
            if scope.validate {
                self.validate_element(node)?;
            }
        }
        let local_count = scope.locals.len();
        let slot = node.tag == "slot" && body.slot_actions(self, source, node, &scope.locals)?;
        if slot {
            scope
                .locals
                .extend(slot_arguments(node).filter_map(use_argument));
        }
        let loop_count = scope.loops.len();
        if matches!(node.tag.as_str(), "for" | "virtual-for") {
            let item = if node.tag == "for" {
                node.loop_inputs()?.1
            } else {
                node.prop("item")
                    .and_then(Entry::as_str)
                    .ok_or_else(|| invalid(node.span, "missing virtual row name"))?
            };
            scope.loops.push((item, node));
            scope.locals.push(item);
            if let Some(index) = loop_index(source.native, node) {
                scope.locals.push(index);
            }
        }
        if let Some(name) = node.text("@pattern-binder") {
            scope.locals.push(name);
        }
        if scope.validate {
            validate_flow_keys(&node.children)?;
        }
        self.compile_children(source, body, scope, (&node.children, depth + 1), false)?;
        if slot {
            body.leave_action_scope();
        }
        scope.locals.truncate(local_count);
        scope.loops.truncate(loop_count);
        Ok(())
    }

    accessors! {
        pub(super) fn check_limit(&self, kind: SandboxLimit, count: usize, span: Span) -> Checked<()> =
            self.sandbox.as_ref().map_or(Ok(()), |sandbox| sandbox.policy.limits.check(kind, count, span));
        pub(super) fn string_limit(&self) -> Option<usize> = Some(self.sandbox.as_ref()?.policy.limits.max_string_bytes);
        pub(super) fn intern(&self, store: &mut DataStore, namespace: Option<&MountId>, path: &str,
            origin: PathOrigin, span: Span) -> Checked<PathId> = {
            let scoped = namespace.map(|mount| mount.qualify(path));
            let name = scoped.as_deref().unwrap_or(path);
            if let Some(sandbox) = &self.sandbox { sandbox.access(store, name, origin, false, span)?; }
            let id = store.path_with_origin(name, origin);
            span.ensure(store.origin(id) == Some(origin) && (origin == PathOrigin::Host || store.privacy(id) != Some(PathPrivacy::Secret)),
                "path is already owned by a different source")?;
            if matches!(name, "$locale.dir" | "$locale.tag") && !store.is_initialized(id) {
                store.refresh_locale_token(id, name);
            }
            Ok(id)
        };
        pub(super) fn theme(&self, name: &str, span: Span) -> Result<&Theme> = self.themes.get(name)
            .ok_or_else(|| invalid(span, format!("unknown theme `{name}`")));
        pub(super) fn custom_tag(&self, tag: &str) -> Option<CustomTagSpec> = crate::schema::registered_tag(&self.custom_tags, tag).copied();
        pub(super) fn has_checked_scope(&self, tag: &str) -> bool =
            self.custom_tag(tag).is_some_and(|spec| spec.checked_scope);
        pub(super) fn for_source<'a>(&'a self, node: &'a Node) -> Option<(&'a str, &'a str)> = {
            let (entry, _, key) = node.loop_inputs().ok()?;
            Some((self.symbols.resolve(self.expression(entry)?.direct_path()?)?, key))
        };
        pub(super) fn template(&self, name: &str, span: Span) -> Result<&[Node]> = match self.templates.get(name) {
            Some(Template::Compiled(index)) => Ok(&self.source.declarations[*index].children), _ => fail(span, format!("unknown template `{name}`")),
        };
        pub(super) fn rules<'a>(&'a self, names: impl Iterator<Item = &'a str>) -> impl Iterator<Item = &'a Rule> =
            names.filter_map(move |name| self.themes.get(name)).flat_map(|theme| &theme.sheet.rules);
        pub(super) fn style_links(&self) -> bool = self.base.sheet.rules.iter()
            .chain(self.rules(self.themes.keys().map(SmolStr::as_str)))
            .any(|rule| rule.properties.iter().any(|(node, _)| node.tag == "anchor" || configuration_link(&node.tag) || SemanticProperty::RELATIONS.iter().any(|field| node.tag == field.name())));
    }
    fn compile_template(&mut self, name: &str, span: Span, depth: usize) -> Checked<()> {
        let template = self
            .templates
            .get_mut(name)
            .ok_or_else(|| invalid(span, format!("unknown template `{name}`")))?;
        let index = match template {
            Template::Compiled(_) => return Ok(()),
            Template::Checking => {
                return Err(invalid(span, format!("template cycle through `{name}`")).into());
            }
            Template::Source(index) => *index,
        };
        *template = Template::Checking;
        let source = self.source.clone();
        self.compile_body(
            &source,
            &source.declarations[index].children,
            index,
            depth,
            true,
        )?;
        self.templates
            .insert(name.into(), Template::Compiled(index));
        Ok(())
    }
    fn validate_element(&self, node: &Node) -> Checked<()> {
        node.validate_host_slot()?;
        node.text_selectable()?;
        node.text_edit_config()?;
        let custom_tag = self.custom_tag(&node.tag);
        for entry in node.entries.iter() {
            if let Some(name) = entry.field().strip_prefix("@fact:") {
                entry.span.ensure(
                    crate::schema::property_kind(&node.tag, name, &self.custom_tags).is_none()
                        && custom_tag.is_none_or(|tag| {
                            !tag.projections()
                                .iter()
                                .any(|part| part.state_attrs.contains(&name))
                        }),
                    "style fact collides with a descriptor fact",
                )?;
            }
        }
        if let Some(spec) = custom_tag {
            spec.validate(self, node)?;
        }
        for entry in node.entries.iter() {
            if self.source.native
                && (native_node_metadata(entry.field()) || entry.field() == "@focus-unavailable")
            {
                continue;
            }
            let span = entry.span;
            if !is_flow(&node.tag)
                && let Some(name) = &entry.name
            {
                validate_authored_property(canonical_property(&node.tag, name), span, custom_tag)?;
            }
            match entry.field() {
                "theme" => {
                    let name = self
                        .source
                        .canonical_name(span.file_id, entry.as_str().unwrap_or_default());
                    self.theme(&name, span)?;
                }
                field if field.starts_with("bind:") => {
                    entry.need(
                        self.expression(entry).and_then(Expr::path_access),
                        "binding requires a path",
                    )?;
                }
                field if field.starts_with("on-") && !is_flow(&node.tag) => {
                    if let Some(name) = entry.as_str()
                        && !self.actions.is_empty()
                    {
                        span.ensure(self.actions.contains(name), "action is not declared")?;
                    }
                }
                field if !is_flow(&node.tag) => {
                    Effect::inline(&self.source, node, field, entry)?;
                }
                _ => {}
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct Scope<'a> {
    outer: Option<&'a Self>,
    pub(super) group: SmolStr,
    pub(super) theme: ThemeScope,
    pub(super) theme_links: Option<&'a ThemeLinks<'a>>,
    row_key: Option<&'a ValueKey>,
    rows: SmallVec<[ValueKey; 4]>,
    pub(super) instance: Option<InstanceId>,
    local_instance: Option<InstanceId>,
    link_scope: usize,
    positional: bool,
    locals: &'a [(&'a str, Expr)],
    outputs: &'a [(&'a str, PathId)],
    context: Option<&'a Context<'a>>,
    slot_context: Option<&'a Context<'a>>,
    slot_sites: Option<&'a [Node]>,
    row: Option<RowScope<'a>>,
    virtual_viewport_site: Option<(Span, bool)>,
    slots: Option<(&'a Self, &'a [Node])>,
    forwarded: &'a [Forwarded<'a>],
    command_context: &'a [Forwarded<'a>],
    bound_parameters: &'a [&'a str],
    parameters: &'a [(&'a str, ParameterSupply)],
    routes: &'a [ParameterRoute<'a>],
    component: Option<&'a str>,
    component_handle: Option<&'a str>,
    attachment_sites: &'a [(
        Span,
        Option<super::attachments::Handle>,
        Option<super::attachments::Attachment>,
    )],
    part_forwards: &'a [super::parts::Forward<'a>],
    component_file: u32,
    component_invocation: usize,
    instance_styles: &'a [InstanceStyle<'a>],
    at_component_root: bool,
    caller_classes: &'a [(&'a Entry, DeclaringScope<'a>)],
    merged: &'a [Forwarded<'a>],
    handlers: &'a [(&'a Node, &'a Scope<'a>)],
    component_event: Option<(&'a Node, &'a Scope<'a>)>,
    pack_handlers: &'a [(&'a Node, &'a Scope<'a>)],
    anchor_wrapper: bool,
    skip_named_slots: bool,
}

type Forwarded<'a> = CallProperty<'a, DeclaringScope<'a>>;

#[derive(Clone, Copy, Debug)]
struct InstanceStyle<'a> {
    rule: &'a Rule,
    scope: &'a Scope<'a>,
    component: &'a str,
    invocation: usize,
    root: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ParameterSupply {
    Omitted,
    Provided,
    ForwardedBinding,
}

#[derive(Clone, Copy, Debug)]
struct ParameterRoute<'a> {
    name: &'a str,
    path: PathAccess<PathId>,
    policy: Option<fret_core::CommitPolicy>,
}

struct ForwardedValue {
    value: Expr,
    writer: Option<PathAccess<PathId>>,
    policy: Option<fret_core::CommitPolicy>,
    present: bool,
}

#[derive(Clone, Copy, Debug)]
struct DeclaringScope<'a> {
    scope: &'a Scope<'a>,
    inherited_binding: bool,
}

#[derive(Default)]
struct InstanceLocals<'a> {
    values: SmallVec<[(&'a str, Expr); 4]>,
    defaults: SmallVec<[(&'a Entry, PathId); 4]>,
    computed: SmallVec<[(&'a Entry, PathId); 2]>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum StateDefaults {
    New,
    Refresh,
    Reset,
}

#[derive(Debug, Default)]
struct Context<'a> {
    outer: Option<&'a Self>,
    values: &'a [(&'a str, PathId)],
}

impl Context<'_> {
    fn lookup(&self, name: &str) -> Option<PathId> {
        std::iter::successors(Some(self), |scope| scope.outer).find_map(|scope| {
            scope
                .values
                .iter()
                .rfind(|(key, _)| *key == name)
                .map(|(_, path)| *path)
        })
    }
}

#[derive(Debug, Clone, Copy)]
struct RowScope<'a> {
    item: &'a str,
    source: Option<PathId>,
    field: &'a str,
    key: &'a ValueKey,
    value: &'a UiValue,
    index: usize,
}

struct SlotContent<'a> {
    caller: &'a Scope<'a>,
    children: &'a [Node],
    slot: Option<&'a Node>,
    relays: SmallVec<[&'a Node; 2]>,
}

enum Local<'a> {
    Expr(&'a Expr),
    Row(RowScope<'a>),
}

impl<'a> Scope<'a> {
    fn parameter_supply(&self, name: &str) -> Option<ParameterSupply> {
        std::iter::successors(Some(self), |scope| scope.outer).find_map(|scope| {
            scope
                .parameters
                .iter()
                .find_map(|(key, supply)| (*key == name).then_some(*supply))
        })
    }

    fn parameter_route(&self, name: &str) -> Option<ParameterRoute<'_>> {
        let owner = std::iter::successors(Some(self), |scope| scope.outer)
            .find(|scope| scope.parameters.iter().any(|(key, _)| *key == name))?;
        owner
            .routes
            .iter()
            .find(|route| route.name == name)
            .copied()
    }

    fn passes_binding(&self, program: &CompiledModule, name: &str, entry: &Entry) -> bool {
        self.bound_parameters.contains(&name) && program.is_parameter_reference(entry, name)
    }

    fn inherit_root_properties(&mut self, scope: &Self) {
        self.forwarded = scope.forwarded;
        self.command_context = scope.command_context;
        self.bound_parameters = scope.bound_parameters;
        self.caller_classes = scope.caller_classes;
        self.merged = scope.merged;
        self.handlers = scope.handlers;
        self.at_component_root = scope.at_component_root;
    }

    accessors! {
        pub(super) fn for_theme(theme: ThemeScope) -> Self = Self { theme, ..Self::default() };
        fn child(&'a self, group: SmolStr) -> Self = Self {
            outer: Some(self), group, theme: self.theme.clone(), theme_links: self.theme_links,
            slots: self.slots, positional: self.positional,
            link_scope: self.link_scope, instance: self.instance, local_instance: self.local_instance,
            rows: self.rows.clone(), context: self.context, slot_context: self.slot_context,
            component: self.component, component_handle: self.component_handle, attachment_sites: self.attachment_sites, part_forwards: self.part_forwards, component_file: self.component_file,
            component_invocation: self.component_invocation, instance_styles: self.instance_styles,
            pack_handlers: self.pack_handlers,
            component_event: self.component_event,
            anchor_wrapper: self.anchor_wrapper,
            ..Self::default()
        };
        pub(super) fn with_theme(&'a self, theme: ThemeScope) -> Self = Self {
            theme, ..self.child(SmolStr::default())
        };
        fn lookup<'p>(&self, path: &'p str) -> Option<(Local<'_>, &'p str)> = {
            if path == "$self.checked" {
                return std::iter::successors(Some(self), |scope| scope.outer).find_map(|scope|
                    scope.locals.iter().find(|(name, _)| *name == path).map(|(_, value)| (Local::Expr(value), "")));
            }
            if token_path(path) { return None; }
            let value = std::iter::successors(Some(self), |scope| scope.outer).find_map(|scope| {
                let suffix = |name| path.strip_prefix(name).and_then(|tail| {
                    if tail.is_empty() { Some(tail) } else { tail.strip_prefix('.') }
                });
                scope.locals.iter().filter_map(|(name, value)| Some((Local::Expr(value), suffix(*name)?)))
                    .min_by_key(|(_, fields)| fields.len())
                    .or_else(|| scope.row.and_then(|row| Some((Local::Row(row), suffix(row.item)?))))
            })?;
            Some(value)
        };
        fn project_slot(&self, name: &str, empty_fallback: bool) -> Option<SlotContent<'a>> = {
            let mut frame = self;
            let mut relays = SmallVec::new();
            loop {
                let (caller, nodes) = frame.slots?;
                let (children, slot) = projected_slot(nodes, name, empty_fallback)?;
                if slot.is_some_and(|slot| slot.flag("@slot-relay")) {
                    relays.extend(slot);
                    frame = caller;
                    continue;
                }
                return Some(SlotContent { caller, children, slot, relays });
            }
        };
    }
}
pub(super) struct Expansion<'a> {
    pub(super) program: &'a CompiledModule,
    pub(super) store: &'a mut DataStore,
    pub(super) namespace: &'a MountId,
    surface: (TreeId, NodeId),
    pub(super) themes: &'a [SmolStr],
    pub(super) watched: FxHashSet<PathId>,
    pub(super) watched_rows: FxHashSet<PathId>,
    pub(super) rtl: bool,
    pub(super) scoped_tokens: FxHashSet<PathId>,
    pub(super) theme_tokens: ThemeTokens,
    pub(super) visits: usize,
    pub(super) bindings: usize,
    attribute_owners: usize,
    pub(super) link_scope: usize,
    pub(super) has_links: bool,
    conditional_parts: usize,
    slot_outputs: FxHashMap<(SmolStr, SmolStr, Vec<ValueKey>), bool>,
    active_slot_probes: FxHashSet<(SmolStr, SmolStr, Vec<ValueKey>)>,
    measuring_output: Option<bool>,
    pub(super) virtual_adapters: Option<&'a super::virtual_adapter::VirtualAdapters>,
    pub(super) instances: Instances,
    pub(super) previous_instances: Option<&'a Instances>,
    pub(super) root_owner: Option<InstanceId>,
    pub(super) root_theme: ThemeScope,
    pub(super) state_defaults: StateDefaults,
    pub(super) choreography: Vec<super::choreography::Observation>,
}
impl Expansion<'_> {
    fn instance(
        &mut self,
        scope: &Scope<'_>,
        node: &Node,
        owner: Option<&str>,
    ) -> Option<InstanceId> {
        let previous = self.previous_instances?;
        let key = InstanceKey {
            parent: scope.instance?,
            site: self.program.sites.as_ref()?.key(node)?.clone(),
            rows: scope.rows.clone(),
        };
        Some(self.instances.preserve(previous, key, owner))
    }

    pub(super) fn theme_instance(&mut self, scope: &Scope<'_>, owner: Option<&Node>) -> InstanceId {
        let site = owner.map_or_else(
            || SmolStr::new_static("theme"),
            |node| {
                let key = self
                    .program
                    .sites
                    .as_ref()
                    .and_then(|sites| sites.key(node));
                format_smolstr!("theme:{}", key.expect("compiled lexical theme owner"))
            },
        );
        let key = InstanceKey {
            parent: scope.instance.expect("lexical theme has an instance"),
            site,
            rows: scope.rows.clone(),
        };
        self.instances.preserve(
            self.previous_instances.expect("previous instances"),
            key,
            None,
        )
    }

    fn instance_locals<'a>(
        &mut self,
        frame: &Scope<'a>,
        nodes: &'a [Node],
    ) -> Checked<InstanceLocals<'a>> {
        let mut locals = InstanceLocals::default();
        let Some(instance) = frame.instance else {
            return Ok(locals);
        };
        for node in nodes
            .iter()
            .filter(|node| matches!(node.tag.as_str(), "state" | "computed" | "out"))
        {
            let name = node.name()?;
            let entry = node.require_arg(1)?;
            let authored = authored_kind(node);
            if matches!(node.tag.as_str(), "computed" | "out") {
                let path = frame
                    .outputs
                    .iter()
                    .find_map(|(output, path)| (*output == name).then_some(*path));
                let path = match path.filter(|_| node.tag == "out") {
                    Some(path) => path,
                    None => self.scoped_local(instance, "computed", name, node.span)?,
                };
                self.store.set_local_kind(path, authored);
                self.store
                    .set_local_type(path, self.program.native_types.get(node.span));
                self.instances.insert(instance, name.into(), authored, path);
                locals.values.push((name, Expr::Direct(path)));
                locals.computed.push((entry, path));
                continue;
            }
            let kind = authored.or_else(|| {
                declaration_kind(node).map(|kind| LocalKind {
                    kind,
                    nullable: false,
                })
            });
            let previous = self
                .previous_instances
                .and_then(|previous| previous.get(instance, name));
            // A hard reset has already cleared the values under these same declarations.
            let resetting = self.state_defaults == StateDefaults::Reset;
            let previous = previous.filter(|(old, path)| {
                self.store.is_local_state(*path)
                    && if let Some(kind) = authored.filter(|_| !resetting) {
                        self.store
                            .get(*path)
                            .is_some_and(|value| kind.accepts(ValueKind::from(value)))
                    } else {
                        *old == kind || node.text("type") == Some("any")
                    }
            });
            let path = if let Some((_, path)) = previous {
                path
            } else {
                let qualified =
                    format_smolstr!("instance.{}.{}.{name}", instance.0, crate::store::next_id());
                self.program.intern(
                    self.store,
                    Some(self.namespace),
                    &qualified,
                    PathOrigin::Local,
                    node.span,
                )?
            };
            if previous.is_none()
                || resetting
                || self.state_defaults == StateDefaults::Refresh
                    && self.store.privacy(path) != Some(PathPrivacy::Secret)
            {
                locals.defaults.push((entry, path));
            }
            self.store.set_local_kind(path, authored);
            self.store
                .set_local_type(path, self.program.native_types.get(node.span));
            self.instances.insert(instance, name.into(), kind, path);
            locals.values.push((name, Expr::Direct(path)));
        }
        Ok(locals)
    }

    fn initialize_instance(
        &mut self,
        scope: &Scope<'_>,
        locals: &InstanceLocals<'_>,
    ) -> Checked<()> {
        for &(entry, path) in &locals.computed {
            let expr = self.bind(scope, entry)?;
            self.queue_scoped_computed(path, expr, entry.span)?;
        }
        for &(entry, path) in &locals.defaults {
            let expr = self.bind(scope, entry)?;
            if self.state_defaults != StateDefaults::Reset
                && !self.store.needs_state_default(path, &expr)
            {
                continue;
            }
            if expr.dependencies().next().is_some() {
                self.store.settle(None)?;
            }
            let value = self.evaluate(&expr, entry.span)?;
            self.publish_state_default(path, expr, value, entry.span)?;
        }
        Ok(())
    }

    fn publish_state_default(
        &mut self,
        path: PathId,
        expr: Expr,
        value: UiValue,
        span: Span,
    ) -> Checked<()> {
        span.ensure(
            self.store.can_set_value(path, &value),
            "incompatible state default",
        )?;
        self.store.initialize_state(path, expr, value);
        Ok(())
    }

    fn scoped_local(
        &mut self,
        instance: InstanceId,
        kind: &str,
        name: &str,
        span: Span,
    ) -> Checked<PathId> {
        let name = format_smolstr!("instance.{}.{kind}.{name}", instance.0);
        let path = self.program.intern(
            self.store,
            Some(self.namespace),
            &name,
            PathOrigin::Local,
            span,
        )?;
        self.scoped_tokens.insert(path);
        Ok(path)
    }

    fn consumers<'a>(
        &self,
        scope: &Scope<'_>,
        nodes: &'a [Node],
    ) -> Result<SmallVec<[(&'a str, Expr); 2]>> {
        nodes
            .iter()
            .filter(|node| node.tag == "consume")
            .map(|node| {
                let name = node.name()?;
                let path = scope
                    .context
                    .and_then(|scope| scope.lookup(name))
                    .ok_or_else(|| {
                        invalid(node.span, format!("no lexical provider for `{name}`"))
                    })?;
                if node.flag("inout-required") {
                    self.check_write(path, node.span)?;
                }
                let value = Expr::Direct(path);
                Ok((
                    node.text("as").unwrap_or(name),
                    if node.flag("inout") {
                        value
                    } else {
                        value.read_only()
                    },
                ))
            })
            .collect()
    }

    fn providers<'a>(
        &mut self,
        scope: &Scope<'_>,
        nodes: &'a [Node],
    ) -> Checked<SmallVec<[(&'a str, PathId); 2]>> {
        let mut values = SmallVec::new();
        for node in nodes.iter().filter(|node| node.tag == "provide") {
            let name = node.name()?;
            let entry = node.require_arg(1)?;
            let path = if node.flag("writable") {
                let target = writable_provider(node)?;
                let access = target.need(
                    self.bind(scope, &target)?.path_access(),
                    "writable provider requires a mutable path and rejects read-only inputs",
                )?;
                self.check_write(access.base, target.span)?;
                match access.channel {
                    Some(channel) => target.need(
                        self.store.project_channel(access.base, channel),
                        "unavailable vector binding",
                    )?,
                    None => access.base,
                }
            } else {
                let expr = self.bind(scope, entry)?;
                let instance = self
                    .instance(scope, node, None)
                    .expect("compiled provider has an instance");
                let path = self.scoped_local(instance, "context", name, node.span)?;
                self.queue_scoped_computed(path, expr, entry.span)?;
                path
            };
            values.push((name, path));
        }
        Ok(values)
    }

    fn check_write(&self, path: PathId, span: Span) -> Checked<()> {
        let source = self.store.row_source_path(path);
        if let Some(sandbox) = &self.program.sandbox
            && let Some(origin) = self.store.origin(source)
        {
            let name = self.store.resolve_path(source).unwrap_or_default();
            sandbox.access(self.store, name, origin, true, span)?;
        }
        span.ensure(
            !self.scoped_tokens.contains(&source) && self.store.is_writable(path),
            "binding path is read-only",
        )?;
        Ok(())
    }

    pub(super) fn root_children<'a>(
        &mut self,
        mut root: Scope<'a>,
        nodes: &[Node],
        template: &'a str,
    ) -> Checked<Vec<Desired>> {
        let mut out = Vec::new();
        if self.program.source.native {
            root = Scope {
                component: Some(template),
                at_component_root: true,
                ..root
            };
        }
        self.template_body(&root, nodes, &mut out, 1, None)?;
        Self::validate_siblings(&out)?;
        Ok(out)
    }

    #[inline(never)]
    fn template_body(
        &mut self,
        frame: &Scope<'_>,
        nodes: &[Node],
        out: &mut Vec<Desired>,
        depth: usize,
        probe: Option<&str>,
    ) -> Checked<()> {
        let consumers = self.consumers(frame, nodes)?;
        let arguments = Box::new(Scope {
            locals: &consumers,
            outputs: frame.outputs,
            ..frame.child(frame.group.clone())
        });
        let output_names = self.block_outputs(&arguments, nodes)?;
        let locals = self.instance_locals(&arguments, nodes)?;
        let mut body = Box::new(Scope {
            locals: &locals.values,
            local_instance: frame.instance.filter(|_| !locals.values.is_empty()),
            slot_sites: Some(nodes),
            ..arguments.child(frame.group.clone())
        });
        body.inherit_root_properties(frame);
        let mut body_values = locals.values.clone();
        body_values.extend(
            output_names
                .iter()
                .map(|(name, path)| (name.as_str(), Expr::Direct(*path))),
        );
        let mut body = Box::new(Scope {
            locals: &body_values,
            ..*body
        });
        body.theme = self.theme_scope(&body, None, nodes)?;
        if depth == 1 {
            self.root_theme = body.theme.clone();
        }
        self.initialize_instance(&body, &locals)?;
        let values = self.providers(&body, nodes)?;
        let exported = Context {
            outer: body.context,
            values: &values,
        };
        if !values.is_empty() {
            body.context = Some(&exported);
        }
        body.slot_context = body.context;
        if let Some(name) = probe {
            self.measure_projections(&body, nodes, name)
        } else {
            self.expand_body(&body, nodes, out, depth)
        }
    }

    pub(super) fn bind(&mut self, scope: &Scope<'_>, entry: &Entry) -> Checked<Expr> {
        self.bind_compiled(scope, entry, self.program.expression(entry))
    }

    fn bind_compiled(
        &mut self,
        scope: &Scope<'_>,
        entry: &Entry,
        compiled: Option<&Expr>,
    ) -> Checked<Expr> {
        let program = self.program;
        let sandbox = program.sandbox.as_ref();
        let symbol = |id| program.symbols.resolve(id).expect("compiled symbol");
        if sandbox.is_some() && (compiled.is_some() || matches!(entry.value, Token(_))) {
            self.count_binding(entry.span)?;
            if let Some(expr) = compiled {
                let cost = expr.op_count(&mut |id| {
                    scope
                        .lookup(symbol(id))
                        .map_or(1, |(arg, fields)| match arg {
                            Local::Expr(arg) => arg
                                .op_count(&mut |_| 1)
                                .saturating_add(usize::from(!fields.is_empty())),
                            Local::Row(_) => 1,
                        })
                });
                program.check_limit(SandboxLimit::ExprOps, cost, entry.span)?;
            }
        }
        let mut error = None;
        let mut resolve = |name: &str| {
            if let Some(reference) = name
                .strip_prefix('&')
                .filter(|reference| !reference.contains('.'))
            {
                return Expr::literal(UiValue::from(format_smolstr!("#{reference}")));
            }
            if let Some(slot) = name.strip_prefix("@slot:") {
                return Expr::literal(Bool(scope.project_slot(slot, false).is_some()));
            }
            if let Some(slot) = name.strip_prefix("@slot_has_output:") {
                return match self.slot_has_output(scope, slot, entry.span) {
                    Ok(output) => Expr::literal(Bool(output)),
                    Err(issue) => {
                        error.get_or_insert(issue);
                        Expr::literal(Null)
                    }
                };
            }
            if let Some(parameter) = name.strip_prefix("@provided:") {
                if let Some(supply) = scope.parameter_supply(parameter) {
                    return Expr::literal(Bool(supply != ParameterSupply::Omitted));
                }
                error.get_or_insert_with(|| {
                    invalid(entry.span, "provided requires a parameter").into()
                });
                return Expr::literal(Null);
            }
            if let Some((probe, target)) = name.split_once(':')
                && matches!(probe, "@connected" | "@local_route")
            {
                let path = match scope.lookup(target) {
                    Some((Local::Expr(expr), "")) => expr.path_access().map(|path| path.base),
                    _ => None,
                };
                let live = path.is_some_and(|path| self.store.is_writable(path));
                return Expr::literal(Bool(if probe == "@connected" {
                    live && scope.parameter_supply(target)
                        == Some(ParameterSupply::ForwardedBinding)
                } else {
                    live && path.and_then(|path| self.store.origin(path)) == Some(PathOrigin::Local)
                        && scope.parameter_supply(target) != Some(ParameterSupply::Provided)
                }));
            }
            if let Some((local, fields)) = scope.lookup(name) {
                return match local {
                    Local::Expr(expr) if fields.is_empty() => expr.clone(),
                    Local::Expr(expr) => {
                        let base = expr.direct_path();
                        let kind = base.and_then(|path| self.store.path_kind(path));
                        let head = &name[..name.len() - fields.len() - 1];
                        match PathAccess::resolve(name, |path| {
                            (path == head).then_some(kind).flatten()
                        }) {
                            Ok(access)
                                if let (Some(base), Some(channel)) = (base, access.channel) =>
                            {
                                Expr::from_path_access(PathAccess {
                                    base,
                                    channel: Some(channel),
                                })
                            }
                            Ok(_) => expr.project(fields),
                            Err(issue) => {
                                error.get_or_insert_with(|| {
                                    invalid(entry.span, issue.to_string()).into()
                                });
                                Expr::literal(Null)
                            }
                        }
                    }
                    Local::Row(row) => {
                        let target = entry.field().starts_with("bind:");
                        let key_read = fields == row.field
                            || fields.is_empty()
                                && row.field == "self"
                                && !matches!(row.value, UiValue::Object(_));
                        if (target && !fields.is_empty() || !target && !key_read)
                            && let Some(list) = row.source
                            && let Some(path) = self
                                .store
                                .project_row(list, row.field, row.key, row.index, fields)
                        {
                            return Expr::Direct(path);
                        }
                        if target {
                            error.get_or_insert_with(|| invalid(entry.span, "cannot bind to a computed loop variable or other non-writable scoped value").into());
                        }
                        Expr::literal(row_field(row.value, fields).cloned().unwrap_or(Null))
                    }
                };
            }
            if name.starts_with('&') && name.contains('.') {
                error.get_or_insert_with(|| invalid(entry.span, "unknown NodeRef output").into());
                return Expr::literal(Null);
            }
            let file = entry.span.file_id;
            let (path, origin) = program
                .source
                .path_name(file, name, |p| program.local.contains(p));
            let global =
                matches!(origin, PathOrigin::Host | PathOrigin::Asset) || is_system_token(name);
            let resolved = if origin == PathOrigin::Token && !global {
                self.token_path(&scope.theme, &path, entry.span)
                    .and_then(|id| {
                        let primary = Expr::Direct(id);
                        if path == name {
                            Ok(primary)
                        } else {
                            let fallback = self.token_path(&scope.theme, name, entry.span)?;
                            Ok(Expr::coalesce(primary, Expr::Direct(fallback)))
                        }
                    })
            } else {
                self.intern(!global, &path, origin, entry.span)
                    .map(Expr::Direct)
            };
            match resolved {
                Ok(expr) => expr,
                Err(issue) => {
                    error.get_or_insert(issue);
                    Expr::literal(Null)
                }
            }
        };
        let expr = match (compiled, &entry.value) {
            (Some(expr), _) => expr.substitute(&mut |id| resolve(symbol(id))),
            (_, Token(token)) => resolve(token),
            (_, Asset(reference)) => Expr::literal(UiValue::Str(
                program
                    .source
                    .asset_uri(entry.span, reference)?
                    .as_str()
                    .into(),
            )),
            _ => Expr::literal(entry.literal().expect("compiled literal")),
        };
        error.map_or(Ok(expr), Err)
    }
    fn forward_value(&mut self, scope: &Scope<'_>, entry: &Entry) -> Checked<ForwardedValue> {
        let (materialize, explicit) = forward_mode(entry).expect("forward binding");
        let expression = self.program.expression(entry);
        let coalesce = expression.and_then(Expr::coalesce_parts);
        let primary = coalesce.as_ref().map(|(primary, _)| primary).or(expression);
        let name = |expr: &Expr| {
            expr.source_path()
                .and_then(|path| self.program.symbols.resolve(path))
        };
        let parameter = primary
            .and_then(name)
            .filter(|name| scope.parameter_supply(name).is_some());
        let omitted = parameter
            .is_some_and(|name| scope.parameter_supply(name) == Some(ParameterSupply::Omitted));
        let alternate = if omitted {
            coalesce.as_ref().map(|(_, fallback)| fallback)
        } else {
            None
        };
        let alternate_name = alternate.and_then(name);
        let selected = alternate.or(expression);
        if (omitted && alternate.is_none()
            || alternate_name
                .is_some_and(|name| scope.parameter_supply(name) == Some(ParameterSupply::Omitted)))
            && !materialize
        {
            return Ok(ForwardedValue {
                value: Expr::literal(Null),
                writer: None,
                policy: explicit,
                present: false,
            });
        }
        let route = if omitted { alternate_name } else { parameter }
            .and_then(|name| scope.parameter_route(name));
        let known_supplied = parameter.is_some_and(|name| {
            matches!(scope.lookup(name), Some((Local::Expr(value), "")) if value.constant().is_some_and(|value| value != &Null))
        });
        let known_route = route.is_some_and(|route| {
            self.store
                .resolve_path(route.path.base)
                .and_then(|path| self.program.externs.get(path))
                .is_some_and(|(contract, _)| !contract.nullable)
        });
        let selected = if let Some((primary, _)) = &coalesce
            && parameter
                .is_some_and(|name| scope.parameter_supply(name) != Some(ParameterSupply::Omitted))
            && (known_supplied || known_route)
        {
            Some(primary)
        } else {
            selected
        };
        let value = self.bind_compiled(scope, entry, selected)?;
        let writer = route.map(|route| route.path).or_else(|| {
            alternate_name.filter(|name| scope.parameter_supply(name).is_none())?;
            value.path_access().filter(|path| {
                self.store.origin(path.base) == Some(PathOrigin::Local)
                    && self.check_write(path.base, entry.span).is_ok()
            })
        });
        let inherited = route.and_then(|route| route.policy);
        entry.span.ensure(
            explicit.zip(inherited).is_none_or(|(a, b)| a == b),
            "conflicting commit policies",
        )?;
        Ok(ForwardedValue {
            value,
            writer,
            policy: explicit.or(inherited),
            present: true,
        })
    }

    fn parameter_route_for<'b>(
        &self,
        scope: &'b Scope<'_>,
        entry: &Entry,
    ) -> Option<ParameterRoute<'b>> {
        let path = self.program.expression(entry)?.path_access()?;
        self.program
            .symbols
            .resolve(path.base)
            .and_then(|name| scope.parameter_route(name))
    }

    accessors! {
        fn intern(&mut self, scoped: bool, path: &str, origin: PathOrigin, span: Span) -> Checked<PathId> = {
            if let Some(id) = self.store.scoped_projection_path(path) {
                if let Some(sandbox) = &self.program.sandbox { sandbox.access(self.store, path, origin, false, span)?; }
                return Ok(id);
            }
            if path.starts_with("$input.") { return Err(invalid(span, format!("unbound input projection `{path}`")).into()); }
            if crate::environment::NAMES.contains(&path) {
                if let Some(sandbox) = &self.program.sandbox { sandbox.access(self.store, path, origin, false, span)?; }
                let (tree, surface) = self.surface;
                return Ok(self.store.surface_environment_path(tree, surface, path).expect("registered surface environment"));
            }
            self.program.intern(self.store, scoped.then_some(self.namespace), path, origin, span)
        };
        fn count_binding(&mut self, span: Span) -> Checked<()> = {
            self.bindings += 1;
            self.program.check_limit(SandboxLimit::Bindings, self.bindings, span)
        };
        fn visit(&mut self, span: Span) -> Checked<()> = {
            self.visits += 1;
            self.program.check_limit(SandboxLimit::Nodes, self.visits, span)
        };
        fn new_link_scope(&mut self) -> usize = {
            self.link_scope += 1;
            self.link_scope
        };
        fn evaluate(&mut self, expr: &Expr, span: Span) -> Checked<UiValue> = {
            span.ensure(expr.self_metrics() == 0, "$self layout metrics need a node property")?;
            self.settle_theme_reads(expr)?;
            let max_bytes = self.program.string_limit().unwrap_or(usize::MAX);
            self.store.evaluate(expr, max_bytes).map_err(|error| match error {
                crate::expr::EvalError::ListScanLimit => self.program.sandbox.as_ref().map_or_else(
                    || invalid(span, error.to_string()).into(),
                    |sandbox| SandboxLimit::ForItems.issue(sandbox.policy.limits.max_for_items, span),
                ),
                _ => crate::store::eval_issue(error, max_bytes, span),
            })
        };
        pub(super) fn install(&mut self, previous: &Definitions, writes: &FxHashSet<SmolStr>) -> Checked<Definitions> = {
            let program = self.program;
            let mut next = Definitions::default();
            let reset = self.state_defaults == StateDefaults::Reset;
            if reset {
                next.externs.clone_from(&previous.externs);
            } else {
                for &id in &previous.externs { self.store.release_extern(id); }
                for (name, (contract, span)) in &program.externs {
                    let id = self.store.register_extern(name, contract.clone()).map_err(|_| invalid(*span, format!("incompatible extern `{name}`")))?;
                    next.externs.push(id);
                }
            }
            let scope = Scope::default();
            let mut first_computed = None;
            let mut defaults = Vec::new();
            let mut changes = Vec::new();
            for Definition { name, entry, computed, kind, linked } in &program.definitions {
                let path = program.intern(self.store, Some(self.namespace), name, PathOrigin::Local, entry.span)?;
                self.store.set_local_kind(path, *kind);
                self.store.set_local_type(path, linked.clone());
                if *computed {
                    next.computed.insert(path);
                    first_computed.get_or_insert(entry.span);
                    let expr = self.bind(&scope, entry)?;
                    entry.span.ensure(expr.self_metrics() == 0, "$self layout metrics need a node property")?;
                    let mut computed = Computed::new(expr, program.string_limit(), entry.span);
                    computed.authored = true;
                    changes.push((path, Some(computed)));
                } else {
                    next.state.insert(path);
                    defaults.push((path, entry, writes.contains(name)));
                }
            }
            if reset {
                for &id in &previous.state { self.store.reset_source(id); }
            } else {
                for &id in previous.state.difference(&next.state) { self.store.reset_source(id); }
            }
            changes.extend(previous.computed.difference(&next.computed).map(|&id| (id, None)));
            self.store
                .replace_computed_internal(changes)
                .map_err(|error| invalid(first_computed.unwrap_or_default(), error.to_string()))?;
            let mut expressions = Vec::new();
            for (path, entry, write) in defaults {
                let force = reset || write;
                if !reset && let Some(value) = entry.literal() {
                    let expr = Expr::literal(value.clone());
                    if force || self.store.needs_state_default(path, &expr) {
                        self.publish_state_default(path, expr, value, entry.span)?;
                    }
                } else {
                    expressions.push((path, entry, force));
                }
            }
            for (path, entry, force) in expressions {
                let expr = self.bind(&scope, entry)?;
                if force || self.store.needs_state_default(path, &expr) {
                    self.store.settle(Some(&next.computed))?;
                    let value = self.evaluate(&expr, entry.span)?;
                    self.publish_state_default(path, expr, value, entry.span)?;
                }
            }
            Ok(next)
        };
        pub(super) fn read(&mut self, scope: &Scope<'_>, entry: &Entry) -> Checked<UiValue> = {
            let expr = self.bind(scope, entry)?;
            if self.program.source.native {
                entry.span.ensure(expr.dependencies().all(|path| !self.store.is_diagnostic_redacted(path)),
                    "secret expression cannot control public topology or effects")?;
            }
            self.watched.extend(expr.dependencies());
            self.evaluate(&expr, entry.span)
        };
        pub(super) fn children(&mut self, scope: &Scope<'_>, nodes: &[Node], depth: usize) -> Checked<Vec<Desired>> = {
            let mut out = Vec::new();
            self.expand(scope, nodes, &mut out, depth)?;
            Self::validate_siblings(&out)?;
            Ok(out)
        };
        fn validate_siblings(out: &[Desired]) -> Checked<()> = {
            let mut seen = FxHashSet::default();
            for Desired { node, .. } in out {
                let key = &node.identity;
                node.span.ensure(key.ordinal.is_some() || seen.insert(key), "duplicate sibling key")?;
            }
            Ok(())
        };
    }
    fn expand(
        &mut self,
        scope: &Scope<'_>,
        nodes: &[Node],
        out: &mut Vec<Desired>,
        depth: usize,
    ) -> Checked<()> {
        if !nodes
            .iter()
            .any(|node| matches!(node.tag.as_str(), "provide" | "consume"))
        {
            return self.expand_body(scope, nodes, out, depth);
        }
        self.expand_with_context(scope, nodes, out, depth)
    }

    #[inline(never)]
    fn expand_with_context(
        &mut self,
        scope: &Scope<'_>,
        nodes: &[Node],
        out: &mut Vec<Desired>,
        depth: usize,
    ) -> Checked<()> {
        let consumers = self.consumers(scope, nodes)?;
        let local = Box::new(Scope {
            locals: &consumers,
            ..scope.child(scope.group.clone())
        });
        let values = self.providers(&local, nodes)?;
        let context = Context {
            outer: local.context,
            values: &values,
        };
        let mut lexical = Box::new(Scope {
            context: Some(&context),
            skip_named_slots: scope.skip_named_slots,
            row_key: scope.row_key,
            ..*local
        });
        lexical.inherit_root_properties(scope);
        self.expand_body(&lexical, nodes, out, depth)
    }

    fn block_outputs(
        &mut self,
        scope: &Scope<'_>,
        nodes: &[Node],
    ) -> Checked<Vec<(SmolStr, PathId)>> {
        let mut outputs = Vec::new();
        if scope.instance.is_none() || !self.program.source.native {
            return Ok(outputs);
        }
        for (node, conditional) in crate::native::types::block_handles(nodes) {
            let handle = node.text("@handle").expect("handle was collected");
            if node.tag != "use" {
                self.native_output_paths(scope, node, handle, conditional, &mut outputs)?;
                continue;
            }
            let callee = self.program.template_name(node.span.file_id, node.name()?);
            for output in self
                .program
                .template(&callee, node.span)?
                .iter()
                .filter(|node| node.tag == "out")
            {
                let field = output.name()?;
                let nullable = output.text("type").is_some_and(|ty| ty.ends_with('?'));
                if !conditional || nullable {
                    self.block_output_path(
                        scope,
                        node,
                        format_smolstr!("&{handle}.{field}"),
                        conditional,
                        &mut outputs,
                    )?;
                }
            }
        }
        Ok(outputs)
    }

    #[inline(never)]
    fn expand_body(
        &mut self,
        scope: &Scope<'_>,
        nodes: &[Node],
        out: &mut Vec<Desired>,
        depth: usize,
    ) -> Checked<()> {
        let links = ((self.program.anchors || self.program.style_anchors)
            && scope.instance.is_some()
            && scope.theme_links.is_none())
        .then(|| ThemeLinks::new(scope, nodes, scope.skip_named_slots));
        let linked = links.as_ref().map(|links| {
            Box::new(Scope {
                theme_links: Some(links),
                ..scope.clone()
            })
        });
        let scope = linked.as_deref().unwrap_or(scope);
        let mut ordinals = FxHashMap::<&str, usize>::default();
        let row_key = scope.row_key.filter(|_| {
            let mut candidates = nodes.iter().filter(|node| projected_content(node));
            candidates.next().is_some() && candidates.next().is_none()
        });
        let program = self.program;
        let mut loops = FxHashMap::default();
        for node in nodes.iter().filter(|n| n.tag == "for" && n.key().is_none()) {
            if let Some(key) = program.for_source(node) {
                *loops.entry(key).or_insert(0_usize) += 1;
            }
        }
        let mut bindings = Vec::new();
        let output_names = self.block_outputs(scope, nodes)?;
        bindings.extend(
            output_names
                .iter()
                .map(|(name, path)| (name.as_str(), Expr::Direct(*path))),
        );
        let mut branch = None;
        for node in nodes {
            let lexical;
            let scope = if bindings.is_empty() {
                scope
            } else {
                lexical = Scope {
                    outer: Some(scope),
                    locals: &bindings,
                    ..scope.clone()
                };
                &lexical
            };
            if node.tag == "let" && program.source.native {
                let value = self.bind(scope, node.require_arg(1)?)?.read_only();
                bindings.push((node.name()?, value));
                continue;
            }
            if self.measuring_output == Some(true) {
                break;
            }
            if node.tag == "@choreography" && self.measuring_output.is_none() {
                let entry = node.prop("observe").expect("lowered observation");
                let value = self.read(scope, entry)?;
                self.choreography.push(super::choreography::Observation {
                    instance: scope.instance.expect("compiled choreography instance"),
                    declaration: node.span,
                    value,
                });
            }
            if !projected_content(node) || scope.skip_named_slots && node.slot_input() {
                continue;
            }
            self.visit(node.span)?;
            self.program
                .check_limit(SandboxLimit::Depth, depth, node.span)?;
            let tag = node.tag.as_str();
            if matches!(tag, "if" | "else-if" | "else" | "for" | "match")
                || node.prop("when").is_some()
            {
                self.conditional_parts += 1;
            }
            let continued = match tag {
                "if" => false,
                "else-if" | "else" => branch.ok_or_else(|| {
                    invalid(node.span, "branch requires a preceding `if` or `else-if`")
                })?,
                _ => {
                    branch = None;
                    false
                }
            };
            if matches!(tag, "if" | "else-if") {
                let matched = !continued && self.condition(scope, node.require_arg(0)?)?;
                branch = Some(continued || matched);
                if !matched {
                    continue;
                }
            } else if tag == "else" {
                branch = None;
                if continued {
                    continue;
                }
            }
            if let Some(guard) = node.prop("when")
                && !self.condition(scope, guard)?
            {
                continue;
            }
            let flow = is_flow(tag);
            let explicit_key = if program.source.native && !flow {
                if let Some(entry) = node.prop("key") {
                    let value = self.read(scope, entry)?;
                    Some(match value {
                        UiValue::Str(key) if !key.is_empty() => key.as_ref().into(),
                        UiValue::I64(key) => format_smolstr!("{key}"),
                        UiValue::U64(key) => format_smolstr!("{key}"),
                        _ => {
                            return Err(invalid(
                                entry.span,
                                "key requires nonempty text or an integer",
                            )
                            .into());
                        }
                    })
                } else {
                    None
                }
            } else {
                None
            };
            let key = explicit_key
                .clone()
                .or_else(|| node.key().map(SmolStr::new))
                .or_else(|| {
                    node.text("@derived-key")
                        .filter(|key| {
                            nodes
                                .iter()
                                .filter(|peer| peer.text("@derived-key") == Some(key))
                                .take(2)
                                .count()
                                == 1
                        })
                        .map(SmolStr::new)
                })
                .or_else(|| {
                    row_key.filter(|_| !flow).map(|key| match key {
                        ValueKey::Str(text) => text.as_ref().into(),
                        ValueKey::I64(value) => format_smolstr!("{value}"),
                        ValueKey::U64(value) => format_smolstr!("{value}"),
                        _ => format_smolstr!("{key:?}"),
                    })
                });
            let ordinal = ordinals.entry(tag).or_default();
            let identity = Identity {
                group: scope.group.clone(),
                ordinal: key.is_none().then_some(*ordinal),
                key: key.unwrap_or_else(|| tag.into()),
            };
            *ordinal += 1;
            let mut child = Box::new(scope.child(SmolStr::default()));
            if !flow {
                if let Some(output) = &mut self.measuring_output {
                    *output = true;
                    continue;
                }
                if scope.theme_links.is_some()
                    && let Some(anchor) = self.opener_reference(&child, scope, node)?
                {
                    child.theme = self.opener_theme(scope, node, &anchor)?;
                }
                if program.source.native {
                    child.forwarded = scope.forwarded;
                }
                child.theme = self.theme_scope(&child, Some(node), &node.children)?;
                let mut desired = self.element(&child, scope, node, identity, depth)?;
                if explicit_key.is_some() {
                    desired.public_key = explicit_key;
                }
                out.push(desired);
                continue;
            }
            child.row_key = row_key;
            child.positional |= identity.ordinal.is_some();
            child.group = if tag == "slot" {
                format_smolstr!(
                    "{}/slot:{:?}:{:?}:{:?}",
                    scope.group,
                    node.name()?,
                    identity.key,
                    identity.ordinal
                )
            } else {
                format_smolstr!("{}/{:?}:{:?}", scope.group, identity.key, identity.ordinal)
            };
            let children = node.children.as_slice();
            match tag {
                "match" if program.source.native => {
                    child.inherit_root_properties(scope);
                    let scrutinee = self.read(scope, node.require_arg(0)?)?;
                    let selected = children.iter().find_map(|arm| {
                        let pattern = program.native_types.pattern(arm.span)?;
                        Some((arm, pattern.binding(), pattern.select(&scrutinee)?))
                    });
                    let (arm, binder, selection) = selected
                        .ok_or_else(|| invalid(node.span, "match did not select an arm"))?;
                    let bindings = binder
                        .zip(selection.payload)
                        .map(|((name, _), value)| (name, Expr::literal(value.clone())));
                    child.group = format_smolstr!(
                        "{}/case:{:?}:{:?}",
                        child.group,
                        arm.text("@site-key"),
                        selection.alternative
                    );
                    child.locals = bindings.as_slice();
                    self.expand(&child, &arm.children, out, depth + 1)?;
                    continue;
                }
                "match" => {
                    child.inherit_root_properties(scope);
                    let select = node.require_arg(0)?;
                    let index = match self.read(scope, select)? {
                        UiValue::I64(index) => usize::try_from(index).ok(),
                        UiValue::U64(index) => usize::try_from(index).ok(),
                        _ => None,
                    };
                    let arm = select.need(
                        index.and_then(|index| children.get(index)),
                        "match did not select an arm",
                    )?;
                    self.expand(&child, std::slice::from_ref(arm), out, depth + 1)?;
                    continue;
                }
                "if" | "else-if" | "else" => {
                    child.theme = self.theme_scope(&child, Some(node), children)?;
                    child.inherit_root_properties(scope);
                }
                "for" => {
                    child.inherit_root_properties(scope);
                    let source = program
                        .for_source(node)
                        .filter(|key| loops.get(key) == Some(&1));
                    if node.key().is_none()
                        && let Some((path, key)) = source
                    {
                        child.group = format_smolstr!("{}/for:{path:?}:{key:?}", scope.group);
                        child.positional = scope.positional;
                    }
                    self.rows(
                        &child,
                        node,
                        out,
                        depth + 1,
                        node.key().is_some() || source.is_some(),
                    )?;
                    continue;
                }
                "use" => {
                    child.theme = self.theme_scope(&child, Some(node), &[])?;
                    self.expand_use(scope, child, node, out, depth + 1, None)?;
                    continue;
                }
                "virtual-for" => {
                    child.inherit_root_properties(scope);
                    self.virtual_rows(&child, node, out, depth + 1)?;
                    continue;
                }
                _ => {
                    self.expand_slot(scope, child, node, children, identity, out, depth)?;
                    continue;
                }
            };
            self.expand(&child, children, out, depth + 1)?;
        }
        Ok(())
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn expand_slot(
        &mut self,
        scope: &Scope<'_>,
        child: Box<Scope<'_>>,
        node: &Node,
        children: &[Node],
        identity: Identity,
        out: &mut Vec<Desired>,
        depth: usize,
    ) -> Checked<()> {
        let projected = scope.project_slot(node.name()?, node.flag("merge-props"));
        let is_projected = projected.is_some();
        let SlotContent {
            caller,
            children,
            slot,
            relays,
        } = projected.unwrap_or(SlotContent {
            caller: scope,
            children,
            slot: Some(node),
            relays: SmallVec::new(),
        });
        let mut group = child.group.clone();
        for relay in relays {
            group = format_smolstr!("{group}/relay:{:?}", relay.key().unwrap_or(node.name()?));
        }
        let values = slot_arguments(node)
            .filter_map(|entry| Some((use_argument(entry)?, entry)))
            .map(|(name, entry)| Ok((slot_alias(slot, name), self.bind(scope, entry)?)))
            .collect::<Checked<Vec<_>>>()?;
        let slot_instance = self.instance(scope, node, None).or(scope.instance);
        let mut next = Box::new(Scope {
            group,
            outer: Some(caller),
            theme: caller.theme.clone(),
            theme_links: None,
            instance: slot_instance,
            local_instance: caller.local_instance,
            slots: caller.slots,
            component: caller.component,
            part_forwards: caller.part_forwards,
            component_file: caller.component_file,
            component_invocation: caller.component_invocation,
            component_event: caller.component_event,
            context: if is_projected {
                scope.slot_context
            } else {
                scope.context
            },
            slot_context: caller.slot_context,
            link_scope: if values.is_empty() {
                caller.link_scope
            } else {
                child.link_scope
            },
            skip_named_slots: slot.is_none(),
            locals: &values,
            ..*child
        });
        next.theme = self.theme_scope(&next, slot, children)?;
        next.inherit_root_properties(scope);
        let mut merged = Vec::<Forwarded<'_>>::new();
        let mut handlers = Vec::new();
        let merge = is_projected && node.flag("merge-props");
        if merge {
            if !self.program.source.native {
                let sites = children.iter().filter(|child| {
                    projected_content(child) && !(slot.is_none() && child.slot_input())
                });
                let mut sites = sites.peekable();
                let root = sites.next();
                let span = slot.or(root).map_or(node.span, |root| root.span);
                span.ensure(
                    root.is_some_and(|root| !is_flow(&root.tag) || root.tag == "use")
                        && sites.peek().is_none(),
                    "a `merge-props` slot requires exactly one projected element",
                )?;
            }
            let owner = DeclaringScope {
                scope,
                inherited_binding: false,
            };
            merged.extend(scope.merged.iter().copied());
            merged.extend(node.entries.iter().filter_map(|entry| {
                let field = use_argument(entry)?;
                Some((field, entry, owner))
            }));
            handlers.push((node, scope));
            handlers.extend_from_slice(scope.handlers);
            next.merged = &merged;
            next.handlers = &handlers;
        }
        let start = out.len();
        if node.flag("@slot-anchor") {
            node.span.ensure(
                scope.anchor_wrapper,
                "controller does not enable its trigger wrapper",
            )?;
            if let Some(output) = &mut self.measuring_output {
                *output = true;
                return Ok(());
            }
            let wrapper = Node {
                tag: "box".into(),
                entries: node
                    .entries
                    .iter()
                    .filter(|entry| matches!(entry.field(), "id" | "@handle" | "part"))
                    .cloned()
                    .collect(),
                children: Vec::new(),
                span: node.span,
                exported: false,
                has_block: false,
            };
            let empty_component = Box::new(Scope::default());
            let mut retained = self.element(scope, &empty_component, &wrapper, identity, depth)?;
            self.expand(&next, children, &mut retained.children, depth + 1)?;
            out.push(retained);
            return Ok(());
        }
        self.expand(&next, children, out, depth + 1)?;
        if merge && self.measuring_output.is_none() {
            slot.or_else(|| {
                children
                    .iter()
                    .find(|node| projected_content(node) && !node.slot_input())
            })
            .map_or(node.span, |root| root.span)
            .ensure(
                out.len() - start == 1,
                "a `merge-props` slot requires exactly one projected element",
            )?;
        }
        Ok(())
    }
    pub(super) fn condition(&mut self, scope: &Scope<'_>, entry: &Entry) -> Checked<bool> {
        let links = scope.theme_links;
        if let Some(value) = links.and_then(|links| links.condition(entry, &scope.theme)) {
            return Ok(value);
        }
        let value = match self.read(scope, entry)? {
            Bool(value) => value,
            Null if !self.program.source.native => false,
            _ => return Err(invalid(entry.span, "condition must resolve to a boolean").into()),
        };
        if let Some(links) = links {
            links.remember_condition(entry, &scope.theme, value);
        }
        Ok(value)
    }

    #[inline(never)]
    fn bind_default_param(
        &mut self,
        values: &[(&str, Expr)],
        parameters: &[(&str, ParameterSupply)],
        theme: &ThemeScope,
        param: &Node,
    ) -> Checked<Expr> {
        let scope = Box::new(Scope {
            locals: values,
            parameters,
            theme: theme.clone(),
            ..Scope::default()
        });
        let entry = param.arg(1).or_else(|| param.prop("default"));
        let value =
            entry.map_or_else(|| Ok(Expr::literal(Null)), |entry| self.bind(&scope, entry))?;
        Ok(parameter_value(Some(param), value))
    }

    #[inline(never)]
    fn expand_use(
        &mut self,
        caller: &Scope<'_>,
        frame: Box<Scope<'_>>,
        call: &Node,
        out: &mut Vec<Desired>,
        depth: usize,
        probe: Option<&str>,
    ) -> Checked<()> {
        let name = self.program.template_name(call.span.file_id, call.name()?);
        let template = self.program.template(&name, call.span)?;
        let owner = self.previous_instances.and_then(|_| {
            let index = self.program.templates.get(&name)?.index()?;
            self.program
                .source
                .template_owner(&self.program.source.declarations[index])
        });
        let params = || template.iter().filter(|node| node.tag == "param");
        let explicit = params().next().is_some();
        let rest = if self.program.source.native {
            self.program
                .templates
                .get(&name)
                .and_then(Template::index)
                .is_some_and(|index| {
                    self.program.source.declarations[index]
                        .prop("@props-pack")
                        .is_some()
                })
        } else {
            template.iter().any(forwards_rest)
        };
        let mut arguments = Vec::<Forwarded<'_>>::new();
        let mut forwarded = Vec::<Forwarded<'_>>::new();
        let mut caller_classes = Vec::new();
        let authored = DeclaringScope {
            scope: caller,
            inherited_binding: false,
        };
        let pass_rest = forwards_rest(call);
        let native = self.program.source.native;
        let mut command_context = Vec::new();
        if native {
            command_context.extend(
                call.entries
                    .iter()
                    .filter(|entry| crate::schema::context_slot_key(entry.field()).is_some())
                    .map(|entry| (entry.field(), entry, authored)),
            );
            command_context.extend_from_slice(caller.command_context);
            forwarded.extend(
                call.entries
                    .iter()
                    .filter(|entry| native_pack(entry))
                    .map(|entry| (entry.field(), entry, authored)),
            );
            if pass_rest {
                forwarded.extend_from_slice(caller.forwarded);
            }
        }
        let properties = call_properties(
            call,
            authored,
            if native { &[] } else { caller.forwarded },
            None,
        );
        for (name, entry, mut declaring_scope) in properties {
            let parameter = parameter_name(name);
            if pass_rest && std::ptr::eq(caller, declaring_scope.scope) {
                declaring_scope.inherited_binding =
                    caller.passes_binding(self.program, parameter, entry);
            }
            if matches!(name, "id" | "key") {
                if rest {
                    forwarded.push((name, entry, declaring_scope));
                }
            } else if params().any(|param| param.name().ok() == Some(parameter))
                || !explicit && !rest
                || name == "class"
            {
                arguments.push((parameter, entry, declaring_scope));
                if name == "class" {
                    caller_classes.push((entry, declaring_scope));
                }
            } else if rest {
                forwarded.push((name, entry, declaring_scope));
            } else {
                return Err(invalid(entry.span, format!("unknown argument `{name}`")).into());
            }
        }
        if native && !forwarded.is_empty() {
            call.span.ensure(rest, "template has no Props receiver")?;
        }
        caller_classes.extend_from_slice(caller.caller_classes);
        let mut values = Vec::new();
        let mut bound_parameters = Vec::new();
        let mut parameters = Vec::new();
        let mut routes = Vec::new();
        for (name, entry, declaring_scope) in arguments {
            let param = params().find(|param| param.name().ok() == Some(name));
            let (value, writer, policy) = if forward_mode(entry).is_some() {
                let selected = self.forward_value(declaring_scope.scope, entry)?;
                if !selected.present {
                    continue;
                }
                (selected.value, selected.writer, selected.policy)
            } else {
                let value = self.bind(declaring_scope.scope, entry)?;
                let binding =
                    entry.field().starts_with("bind:") || declaring_scope.inherited_binding;
                let writer = if native && binding {
                    Some(entry.need(value.path_access(), "parameter requires a writable route")?)
                } else {
                    None
                };
                let explicit = entry.annotation.as_deref().and_then(commit_policy);
                let inherited = binding
                    .then(|| self.parameter_route_for(declaring_scope.scope, entry))
                    .flatten()
                    .and_then(|route| route.policy);
                entry.span.ensure(
                    explicit.zip(inherited).is_none_or(|(a, b)| a == b),
                    "conflicting commit policies",
                )?;
                (value, writer, explicit.or(inherited))
            };
            let binding = writer.is_some()
                || !native
                    && (entry.field().starts_with("bind:") || declaring_scope.inherited_binding);
            if native && let Some(param) = param {
                entry.span.ensure(
                    !binding || param.flag("inout"),
                    "parameter does not accept a writable route",
                )?;
            }
            if let Some(path) = writer {
                self.check_write(path.base, entry.span)?;
                routes.push(ParameterRoute { name, path, policy });
            }
            values.push((name, parameter_value(param, value)));
            parameters.push((
                name,
                if binding {
                    ParameterSupply::ForwardedBinding
                } else {
                    ParameterSupply::Provided
                },
            ));
            if binding {
                bound_parameters.push(name);
            }
        }
        for param in params() {
            let name = param.name()?;
            if native && param.flag("inout-required") && !bound_parameters.contains(&name) {
                return Err(invalid(
                    call.span,
                    format!("parameter `{name}` requires a writable route"),
                )
                .into());
            }
            if values.iter().any(|&(existing, _)| existing == name) {
                continue;
            }
            if param.flag("required") {
                return Err(
                    invalid(call.span, format!("missing required argument `{name}`")).into(),
                );
            }
            let value = self.bind_default_param(&values, &parameters, &frame.theme, param)?;
            values.push((name, value));
            parameters.push((name, ParameterSupply::Omitted));
        }
        let mut handlers = Vec::new();
        if !native
            && call
                .children
                .iter()
                .any(|node| node.tag == "on" && !node.flag("@pack-event"))
        {
            handlers.push((call, caller));
        }
        handlers.extend_from_slice(caller.handlers);
        let mut pack_handlers = Vec::new();
        pack_handlers.extend(
            call.children
                .iter()
                .filter(|node| node.flag("@pack-event"))
                .map(|node| (node, caller)),
        );
        if pass_rest {
            pack_handlers.extend_from_slice(caller.pack_handlers);
        }
        if !pack_handlers.is_empty() {
            call.span.ensure(rest, "template has no Props receiver")?;
        }
        let mut part_forwards = Vec::new();
        let invocation = self.new_link_scope();
        let mut instance_styles = Vec::new();
        instance_styles.extend(caller.instance_styles.iter().map(|style| InstanceStyle {
            root: style.root && caller.at_component_root,
            ..*style
        }));
        instance_styles.extend(
            call.children
                .iter()
                .filter_map(|block| self.program.attached_styles.get(block.span))
                .map(|rule| InstanceStyle {
                    rule,
                    scope: caller,
                    component: &name,
                    invocation,
                    root: true,
                }),
        );
        for (public, target, _) in super::parts::exports(call) {
            if let Some(component) = caller.component {
                part_forwards.push(super::parts::Forward {
                    target,
                    endpoint: super::parts::Endpoint {
                        component: component.into(),
                        name: public.into(),
                        scope_file: caller.component_file,
                        invocation_scope: caller.component_invocation,
                    },
                });
                if let Some(handle) = caller.component_handle {
                    part_forwards.push(super::parts::Forward {
                        target,
                        endpoint: super::parts::Endpoint {
                            component: format_smolstr!("&{handle}"),
                            name: public.into(),
                            scope_file: caller.component_file,
                            invocation_scope: caller.component_invocation,
                        },
                    });
                }
                part_forwards.extend(
                    caller
                        .part_forwards
                        .iter()
                        .filter(|forward| forward.target == public)
                        .map(|forward| super::parts::Forward {
                            target,
                            endpoint: forward.endpoint.clone(),
                        }),
                );
            }
        }
        let call_instance = self
            .instance(caller, call, owner.as_deref())
            .or(caller.instance);
        let mut outputs = SmallVec::<[_; 2]>::new();
        if let Some(handle) = call.text("@handle") {
            for output in template.iter().filter(|node| node.tag == "out") {
                let name = output.name()?;
                let reference = format_smolstr!("&{handle}.{name}");
                if let Some((Local::Expr(Expr::Direct(path)), "")) = caller.lookup(&reference) {
                    outputs.push((name, *path));
                }
            }
        }
        let mut sites = caller
            .attachment_sites
            .iter()
            .cloned()
            .collect::<SmallVec<[_; 2]>>();
        if let Some(site) = self.program.attachments.primary_site(call.span) {
            sites.push((
                site,
                attachment_handle(caller, call),
                attachment_from(caller, call),
            ));
        }
        let next = Box::new(Scope {
            locals: &values,
            outputs: &outputs,
            outer: None,
            slots: Some((caller, &call.children)),
            link_scope: invocation,
            theme_links: None,
            forwarded: &forwarded,
            command_context: &command_context,
            caller_classes: &caller_classes,
            handlers: &handlers,
            component_event: native.then_some((call, caller)),
            pack_handlers: &pack_handlers,
            merged: caller.merged,
            bound_parameters: &bound_parameters,
            parameters: &parameters,
            routes: &routes,
            component: Some(&name),
            component_handle: call.text("@handle"),
            attachment_sites: &sites,
            part_forwards: &part_forwards,
            component_file: call.span.file_id,
            component_invocation: invocation,
            at_component_root: true,
            instance_styles: &instance_styles,
            instance: call_instance,
            ..*frame
        });
        self.template_body(&next, template, out, depth, probe)
    }
    fn rows(
        &mut self,
        scope: &Scope<'_>,
        node: &Node,
        out: &mut Vec<Desired>,
        depth: usize,
        stable: bool,
    ) -> Checked<()> {
        self.visit_rows(scope, node, stable, |expansion, row| {
            expansion.expand(row, &node.children, out, depth)
        })
    }

    fn visit_rows(
        &mut self,
        scope: &Scope<'_>,
        node: &Node,
        stable: bool,
        mut visit: impl FnMut(&mut Self, &Scope<'_>) -> Checked<()>,
    ) -> Checked<()> {
        let (input, item, key) = node.loop_inputs()?;
        let caller = scope.outer.expect("loop caller");
        let input_expr = self.bind(caller, input)?;
        let direct = input_expr.direct_path();
        if let Some(list) = direct {
            self.watched_rows.insert(list);
        } else {
            self.watched.extend(input_expr.dependencies());
        }
        let rows = match self.evaluate(&input_expr, input.span)? {
            List(rows) => rows,
            Null => return Ok(()),
            _ => return Err(invalid(input.span, "`for` requires a list value").into()),
        };
        if self.program.source.native
            && let Some(max) = super::virtual_adapter::virtual_budget(node, "@bounded-max")?
        {
            input.span.ensure(
                rows.len() <= max as usize,
                "loop exceeds its @bounded maximum",
            )?;
        }
        self.program
            .check_limit(SandboxLimit::ForItems, rows.len(), input.span)?;
        let mut seen = FxHashSet::default();
        for (index, row) in rows.iter().enumerate() {
            self.visit(input.span)?;
            let Some(value) = row_key(row, key) else {
                return Err(
                    invalid(input.span, format!("row requires a stable `{key}` key")).into(),
                );
            };
            if let ValueKey::Str(text) = &value {
                self.program
                    .check_limit(SandboxLimit::StringBytes, text.len(), input.span)?;
            }
            let group = format_smolstr!("{}/{value:?}", scope.group);
            input
                .span
                .ensure(seen.insert(value.clone()), "duplicate row key")?;
            let locals = loop_index(self.program.source.native, node)
                .map(|name| (name, Expr::literal(UiValue::I64(index as i64))));
            let mut chain = scope.rows.clone();
            if scope.instance.is_some() {
                chain.push(value.clone());
            }
            let mut child = Scope {
                locals: locals.as_slice(),
                rows: chain,
                row_key: stable.then_some(&value),
                row: Some(RowScope {
                    item,
                    source: direct,
                    field: key,
                    key: &value,
                    value: row,
                    index,
                }),
                link_scope: self.new_link_scope(),
                theme_links: None,
                ..scope.child(group)
            };
            child.inherit_root_properties(scope);
            child.theme = self.theme_scope(&child, Some(node), &node.children)?;
            visit(self, &child)?;
        }
        Ok(())
    }
    pub(super) fn style_properties(
        &mut self,
        tag: &str,
        file: u32,
        state: &NodeStyleState,
        runtime: RuntimeAttrs<'_>,
    ) -> Checked<StyleRules> {
        let program = self.program;
        let rules = program.matching_style_rules(tag, file, state, self.themes);
        let scope = Scope::for_theme(state.theme.clone());
        let mut styles = StyleRules::default();
        for (_, rule, selector) in rules {
            self.append_style(&mut styles, (tag, state, runtime), &scope, rule, selector)?;
        }
        styles.finish();
        Ok(styles)
    }

    fn append_style(
        &mut self,
        styles: &mut StyleRules,
        (tag, state, runtime): (&str, &NodeStyleState, RuntimeAttrs<'_>),
        scope: &Scope<'_>,
        rule: &Rule,
        selector: Arc<super::style::Selector>,
    ) -> Checked<()> {
        let program = self.program;
        let spec = program.custom_tag(tag);
        let start = styles.props.len();
        let token_scope;
        let scope = if rule.tokens.is_empty() {
            scope
        } else {
            token_scope =
                scope.with_theme(self.rule_token_scope(scope, rule.span, &rule.tokens)?);
            &token_scope
        };
        for (decl, effect) in &rule.properties {
            let prop = canonical_property(tag, &decl.tag);
            let value = match effect {
                Some(effect) => {
                    let entries = if decl
                        .entries
                        .iter()
                        .any(|entry| matches!(entry.value, Asset(_)))
                    {
                        decl.entries
                            .iter()
                            .map(|entry| program.effect_entry(entry))
                            .collect::<Result<_>>()?
                    } else {
                        decl.entries.clone()
                    };
                    let effect = effect.resolve(|entry| self.read(scope, entry))?;
                    PropertyValue::Declaration(entries, effect)
                }
                None => self.property(
                    scope,
                    prop,
                    decl.require_arg(0)?,
                    (tag, spec),
                    decl.text("fallback"),
                    (false, None),
                )?,
            };
            styles
                .props
                .push(Property(prop.into(), value, Some(decl.span)));
        }
        styles.track(start, rule, selector, tag, state, runtime);
        Ok(())
    }

    fn opener_reference(
        &mut self,
        scope: &Scope<'_>,
        component: &Scope<'_>,
        node: &Node,
    ) -> Checked<Option<SmolStr>> {
        let program = self.program;
        let forwarded_anchor = forwards_rest(node)
            && component
                .forwarded
                .iter()
                .any(|(name, ..)| *name == "anchor");
        if node.prop("anchor").is_none() && !forwarded_anchor && !program.style_anchors {
            return Ok(None);
        }
        let props = element_declarations(
            node,
            DeclaringScope {
                scope,
                inherited_binding: false,
            },
            component.forwarded,
            component.caller_classes,
            component.merged,
        );
        let anchor = if let Some((_, _, entry, declaring_scope)) =
            props.iter().find(|(name, ..)| *name == "anchor")
        {
            self.read(declaring_scope.scope, entry)?
        } else if program.style_anchors {
            let mut state = NodeStyleState {
                theme: scope.theme.clone(),
                selector_id: if program.source.native {
                    node.text("@handle")
                } else {
                    selector_key(node, &props)
                }
                .map(Into::into),
                rtl: self.rtl,
                ..NodeStyleState::default()
            };
            let mut selector_props = SmallVec::<[_; 4]>::new();
            for (name, _, entry, declaring_scope) in props {
                if matches!(name, "class" | "@caller-class" | "part" | "direction")
                    || name.starts_with("class:")
                    || name.starts_with("@fact:")
                    || program.selector_attrs.contains(name)
                {
                    let value = self.read(declaring_scope.scope, entry)?;
                    selector_props.push(Property(
                        name.into(),
                        PropertyValue::Literal(value),
                        Some(entry.span),
                    ));
                }
            }
            selector_state(
                program,
                self.store,
                &selector_props,
                (program.string_limit(), None),
                &mut state,
            );
            let rules = self.style_properties(&node.tag, node.span.file_id, &state, None)?;
            if let Some((_, Property(_, value, _))) = rules
                .props
                .iter()
                .enumerate()
                .rfind(|(index, Property(name, ..))| name == "anchor" && rules.applies(*index))
            {
                if let PropertyValue::Bound(expr) = value {
                    self.watched.extend(expr.dependencies());
                }
                self.settle_theme_tokens()?;
                value.evaluate(self.store, program.string_limit())
            } else {
                Null
            }
        } else {
            Null
        };
        Ok(anchor
            .as_str()
            .and_then(|value| value.strip_prefix('#'))
            .filter(|name| !name.is_empty())
            .map(Into::into))
    }

    fn element(
        &mut self,
        scope: &Scope<'_>,
        component: &Scope<'_>,
        node: &Node,
        identity: Identity,
        depth: usize,
    ) -> Checked<Desired> {
        if node
            .entries
            .iter()
            .any(|entry| entry.field().starts_with("@fact:"))
        {
            self.attribute_owners += 1;
            self.program.check_limit(
                SandboxLimit::AttributeOwners,
                self.attribute_owners,
                node.span,
            )?;
        }
        let mut props = Vec::new();
        let text_selectable = node.text_selectable()?;
        let text_edit = node.text_edit_config()?;
        let spec = self.program.custom_tag(&node.tag);
        let virtual_viewport = self.virtual_viewport(scope, node)?;
        let mut effective = element_declarations(
            node,
            DeclaringScope {
                scope,
                inherited_binding: false,
            },
            component.forwarded,
            component.caller_classes,
            component.merged,
        );
        for &(field, entry, owner) in component.command_context {
            let key = command_context_name(field);
            effective.retain(|(name, ..)| command_context_name(name) != key);
            effective.push((field, false, entry, owner));
        }
        let mut style = NodeStyleState {
            theme: scope.theme.clone(),
            selector_id: if self.program.source.native {
                node.text("@handle")
            } else {
                selector_key(node, &effective)
            }
            .map(Into::into),
            part: node.text("part").map(Into::into),
            rtl: self.rtl,
            ..NodeStyleState::default()
        };
        if let Some(component) = scope.component {
            let mut endpoints = Vec::new();
            for (public, _, _) in super::parts::exports(node) {
                endpoints.push(super::parts::Endpoint {
                    component: component.into(),
                    name: public.into(),
                    scope_file: scope.component_file,
                    invocation_scope: scope.component_invocation,
                });
                if let Some(handle) = scope.component_handle {
                    endpoints.push(super::parts::Endpoint {
                        component: format_smolstr!("&{handle}"),
                        name: public.into(),
                        scope_file: scope.component_file,
                        invocation_scope: scope.component_invocation,
                    });
                }
                endpoints.extend(
                    scope
                        .part_forwards
                        .iter()
                        .filter(|forward| forward.target == public)
                        .map(|forward| forward.endpoint.clone()),
                );
            }
            if !endpoints.is_empty() {
                style.endpoints = Some(endpoints.into());
            }
        }
        let mut writes = WriteBindings::new();
        let sandbox = self.program.sandbox.as_ref();
        let commit = if let Some((_, _, entry, declaring_scope)) =
            effective.iter().find(|(field, ..)| *field == "commit")
        {
            let value = self.read(declaring_scope.scope, entry)?;
            entry.need(
                value.as_str().and_then(commit_policy),
                "expected change, blur, or enter",
            )?
        } else {
            Default::default()
        };
        let passes_parameters = !component.bound_parameters.is_empty() && forwards_rest(node);
        let mut child_values = SmallVec::<[_; 1]>::new();
        let mut visual = None;
        for (prop, binding, entry, declaring_scope) in effective {
            if prop.starts_with("@fact:") {
                let expr = self.bind(declaring_scope.scope, entry)?;
                let value = match expr.constant() {
                    Some(value) => PropertyValue::Literal(value.clone()),
                    None => {
                        self.count_binding(entry.span)?;
                        PropertyValue::Bound(expr.into())
                    }
                };
                props.push(Property(prop.into(), value, Some(entry.span)));
                continue;
            }
            if prop == "material"
                && let Some(sandbox) = sandbox
            {
                sandbox.policy.allowed_tags.require_material(entry.span)?;
            }
            if matches!(prop, "commit" | "theme" | "fallback" | "when")
                || self.program.source.native && native_node_metadata(prop)
                || (prop == "key" || prop == "id" && node.tag != "render-slot")
                    && !self.program.selector_attrs.contains(prop)
                || text_edit.is_some() && text_config::is_option(prop)
                || node.tag == "text" && prop == "selectable"
            {
                continue;
            }
            // A root forwarding its arguments can expose a consumed parameter as a
            // two-way property. Keep the direction of the winning caller argument.
            let mut binding = binding
                || declaring_scope.inherited_binding
                || passes_parameters
                    && std::ptr::eq(scope, declaring_scope.scope)
                    && component.passes_binding(self.program, prop, entry);
            let mut commit = commit;
            if self.program.source.native
                && let Some(policy) = entry.annotation.as_deref().and_then(commit_policy)
            {
                commit = policy;
            }
            if self.program.source.native
                && binding
                && let Some(inherited) = self
                    .parameter_route_for(declaring_scope.scope, entry)
                    .and_then(|route| route.policy)
            {
                entry.span.ensure(
                    entry
                        .annotation
                        .as_deref()
                        .and_then(commit_policy)
                        .is_none_or(|explicit| explicit == inherited),
                    "conflicting commit policies",
                )?;
                commit = inherited;
            }
            if let Some(pack_commit) = entry
                .annotation
                .as_deref()
                .and_then(|value| value.strip_prefix("@native-pack:"))
            {
                commit = commit_policy(pack_commit).unwrap_or_default();
            }
            let mut override_value = None;
            let mut writer = None;
            if forward_mode(entry).is_some() {
                let selected = self.forward_value(declaring_scope.scope, entry)?;
                if !selected.present {
                    continue;
                }
                writer = selected.writer;
                override_value = Some(selected.value);
                binding = writer.is_some();
                if let Some(policy) = selected.policy {
                    commit = policy;
                }
            }
            if prop == "visual-from" {
                let link = match &entry.value {
                    Literal(UiValue::Str(text)) if !binding => VisualLink::parse(text),
                    _ => None,
                };
                visual = Some(entry.need(link, "visual-from expects a literal '#id state ...'")?);
                continue;
            }
            let value = if !binding
                && let Some(effect) = Effect::inline(&self.program.source, node, prop, entry)?
            {
                PropertyValue::Declaration(Arc::from([self.program.effect_entry(entry)?]), effect)
            } else {
                self.property(
                    declaring_scope.scope,
                    prop,
                    entry,
                    (&node.tag, spec),
                    node.text("fallback"),
                    (binding, override_value),
                )?
            };
            if binding
                && !matches!(prop, "id" | "key")
                && (writer.is_some() || !matches!(value, PropertyValue::Literal(_)))
            {
                let direct = writer.and_then(|path| match path.channel {
                    Some(channel) => self.store.project_channel(path.base, channel),
                    None => Some(path.base),
                });
                let path = entry.need(
                    direct.or_else(|| value.path()),
                    "cannot bind to a computed loop variable or other read-only scoped value",
                )?;
                self.check_write(path, entry.span)?;
                let commit = if spec.and_then(|spec| spec.presence_property()) == Some(prop) {
                    fret_core::CommitPolicy::Change
                } else {
                    commit
                };
                writes.push((prop.into(), WriteBinding { path, commit }));
            }
            if prop == "checked"
                && !node.children.is_empty()
                && spec.is_some_and(|spec| spec.checked_scope)
            {
                let value = match &value {
                    PropertyValue::Bound(BindingExpr::Direct(path)) => Expr::Direct(*path),
                    PropertyValue::Bound(BindingExpr::Expr(expr)) => (**expr).clone(),
                    PropertyValue::Literal(value) => Expr::literal(value.clone()),
                    PropertyValue::Declaration(..) => Expr::literal(Null),
                };
                child_values.push(("$self.checked", value));
            }
            props.push(Property(prop.into(), value, Some(entry.span)));
        }
        for name in ["class", "@caller-class"] {
            if props
                .iter()
                .filter(|Property(prop, ..)| prop == name)
                .take(2)
                .count()
                < 2
            {
                continue;
            }
            let mut classes = SmallVec::new();
            let mut source = None;
            props.retain(|Property(prop, value, span)| {
                if prop != name {
                    return true;
                }
                classes.push(handler_value(value));
                source = *span;
                false
            });
            let expr = Expr::class_list(classes);
            if let Some(sandbox) = sandbox {
                sandbox.policy.limits.check(
                    SandboxLimit::ExprOps,
                    expr.op_count(&mut |_| 1),
                    source.unwrap_or(node.span),
                )?;
            }
            let value = match expr.constant() {
                Some(value) => PropertyValue::Literal(value.clone()),
                None => PropertyValue::Bound(expr.into()),
            };
            props.push(Property(name.into(), value, source));
        }
        let max_string_bytes = self.program.string_limit();
        self.settle_theme_properties(&props)?;
        selector_state(
            self.program,
            self.store,
            &props,
            (max_string_bytes, None),
            &mut style,
        );
        let mut rules = self.style_properties(&node.tag, node.span.file_id, &style, None)?;
        let program = self.program;
        for rule in node
            .children
            .iter()
            .filter_map(|block| program.attached_styles.get(block.span))
        {
            self.append_style(
                &mut rules,
                (&node.tag, &style, None),
                scope,
                rule,
                rule.local_selector(),
            )?;
        }
        for instance in scope.instance_styles {
            let root = component.at_component_root && instance.root;
            if let Some(selector) = instance.rule.instance_selector(
                root,
                instance.component,
                instance.invocation,
                &style,
            ) {
                self.append_style(
                    &mut rules,
                    (&node.tag, &style, None),
                    instance.scope,
                    instance.rule,
                    selector,
                )?;
            }
        }
        rules.finish();
        if program.source.native
            && props
                .iter()
                .chain(&rules.props)
                .any(|Property(_, value, _)| {
                    matches!(
                        value,
                        PropertyValue::Declaration(_, Effect::Cue(_, Some(_)))
                    )
                })
        {
            for Property(_, value, span) in props.iter().chain(&rules.props) {
                if let PropertyValue::Bound(binding) = value {
                    span.unwrap_or(node.span).ensure(
                        binding
                            .dependencies()
                            .all(|path| !self.store.is_diagnostic_redacted(path)),
                        "secret expression cannot influence a public cue or haptic",
                    )?;
                }
            }
        }
        let outputs = self.native_outputs(scope, node, spec);
        let mut controller_outputs = Vec::new();
        for (path, output, default) in outputs
            .iter()
            .filter(|(_, output, _)| output.source == "root")
        {
            let value = value_outputs::authored_value(
                rules
                    .props
                    .iter()
                    .enumerate()
                    .filter(|(index, _)| rules.applies(*index))
                    .map(|(_, prop)| prop)
                    .chain(&props)
                    .rev(),
                &output.key,
                default.as_deref(),
            );
            self.bind_native_output(
                node.span,
                &identity,
                *path,
                output,
                value,
                &mut controller_outputs,
            )?;
        }
        let event = EventConfig::read(self.program, self.store, &props, max_string_bytes, true)?;
        let handlers = self.element_handlers(scope, component, node, &props)?;
        if program.source.native && (handlers.is_some() || !event.actions.is_empty()) {
            for Property(name, value, span) in props.iter().chain(&rules.props) {
                if !matches!(
                    name.as_str(),
                    "disabled"
                        | "enabled"
                        | "visible"
                        | "visibility"
                        | "display"
                        | "open"
                        | "inert"
                        | "pointer-events"
                ) {
                    continue;
                }
                if let PropertyValue::Bound(binding) = value {
                    span.unwrap_or(node.span).ensure(
                        binding
                            .dependencies()
                            .all(|path| !self.store.is_diagnostic_redacted(path)),
                        "secret expression cannot control public action eligibility",
                    )?;
                }
            }
        }
        let presence = spec
            .and_then(|tag| {
                let port = tag
                    .ports()
                    .iter()
                    .find(|port| port.phase == crate::schema::PortPhase::Presence)?;
                Some(super::PresenceProperties {
                    primary: port.name,
                    default: port.default_prop,
                })
            })
            .or_else(|| {
                (spec.is_none()
                    && props
                        .iter()
                        .chain(&rules.props)
                        .any(|Property(name, ..)| name == "layer"))
                .then_some(super::PresenceProperties {
                    primary: "open",
                    default: None,
                })
            });
        if let Some(presence) = presence {
            for Property(_, value, span) in
                rules
                    .props
                    .iter()
                    .chain(&props)
                    .filter(|Property(key, ..)| {
                        key == presence.primary || Some(key.as_str()) == presence.default
                    })
            {
                if !matches!(value, PropertyValue::Bound(BindingExpr::Direct(path)) if !self.store.is_initialized(*path))
                {
                    span.unwrap_or(node.span).ensure(
                        value
                            .evaluate(self.store, max_string_bytes)
                            .as_bool()
                            .is_some(),
                        "presence port requires a non-null boolean",
                    )?;
                }
            }
        }
        if sandbox.is_some() {
            self.check_edge_bindings(rules.props.iter().chain(&props))?;
        }
        writes.sort_by(|(left, _), (right, _)| left.cmp(right));
        let seeds = if max_string_bytes.is_some() || program.source.native {
            self.settle_theme_tokens()?;
            rules
                .props
                .iter()
                .chain(&props)
                .map(|Property(name, value, span)| match value {
                    PropertyValue::Bound(expr) if !super::configuration::event_property(name) => {
                        let max = max_string_bytes.unwrap_or(usize::MAX);
                        match self.store.evaluate_binding(expr, max) {
                            Ok(value) => Ok(Some(value)),
                            Err(crate::expr::EvalError::Arithmetic(fault))
                                if program.source.native
                                    && presentation_fault_fallback(&node.tag, name) =>
                            {
                                if expr
                                    .dependencies()
                                    .all(|path| !self.store.is_diagnostic_redacted(path))
                                {
                                    self.store.record_presentation_fault(fault);
                                }
                                Ok(None)
                            }
                            Err(crate::expr::EvalError::InvalidNativeOperand)
                                if sandbox.is_none()
                                    && (name == "class"
                                        || presentation_fault_fallback(&node.tag, name)) =>
                            {
                                Ok(None)
                            }
                            Err(error) => Err(crate::store::eval_issue(
                                error,
                                max,
                                span.unwrap_or_default(),
                            )),
                        }
                    }
                    _ => Ok(None),
                })
                .collect::<Checked<_>>()?
        } else {
            Vec::new()
        };
        if let Some(layout) = program.native_types.material_layout(&node.tag)
            && let Some((index, Property(_, property, span))) = rules
                .props
                .iter()
                .enumerate()
                .filter(|(index, _)| rules.applies(*index))
                .chain(
                    props
                        .iter()
                        .enumerate()
                        .map(|(index, prop)| (rules.props.len() + index, prop)),
                )
                .rfind(|(_, Property(name, ..))| name == "material")
        {
            let value = seeds.get(index).and_then(Option::as_ref);
            let evaluated;
            let value = if let Some(value) = value {
                value
            } else {
                evaluated = property.evaluate(self.store, max_string_bytes);
                &evaluated
            };
            self.store
                .resolve_material(value, property.path(), layout)
                .map_err(|error| invalid(span.unwrap_or(node.span), error.to_string()))?;
        }
        let has_links = visual.is_some()
            || props.iter().chain(&rules.props).any(|Property(name, ..)| {
                name == "anchor"
                    || configuration_link(name)
                    || SemanticProperty::RELATIONS
                        .iter()
                        .any(|field| name == field.name())
            });
        self.has_links |= has_links;
        let conditional_before = self.conditional_parts;
        let controller_scope;
        let scope = if program.source.native && spec.is_some_and(|spec| !spec.parts().is_empty()) {
            let anchor_wrapper = if let Some(Property(_, value, span)) = props
                .iter()
                .find(|Property(name, ..)| name == "trigger-wrapper")
            {
                let expr = handler_value(value);
                self.watched.extend(expr.dependencies());
                self.evaluate(&expr, span.unwrap_or(node.span))?
                    .as_bool()
                    .unwrap_or_default()
            } else {
                false
            };
            controller_scope = Scope {
                anchor_wrapper,
                ..scope.clone()
            };
            &controller_scope
        } else {
            scope
        };
        let public_key = if program.source.native {
            node.text("key")
                .or_else(|| node.text("id"))
                .map(SmolStr::new)
                .or_else(|| {
                    (scope.row_key.is_some()
                        && node.text("@handle").is_none()
                        && identity.ordinal.is_none())
                    .then(|| identity.key.clone())
                })
        } else {
            identity.ordinal.is_none().then(|| identity.key.clone())
        };
        let mut endpoint = super::attachments::Endpoint::default();
        if program.attachments.primary_site(node.span).is_some() {
            endpoint.handles.extend(attachment_handle(scope, node));
            endpoint.attachment = attachment_from(scope, node);
        }
        for (site, handle, attach) in scope.attachment_sites {
            if *site == node.span {
                endpoint.handles.extend(handle.clone());
                if endpoint.attachment.is_none() {
                    endpoint.attachment = attach.clone();
                }
            }
        }
        let viewport_scope;
        let scope = if let Some(owner) = &virtual_viewport {
            viewport_scope = Scope {
                virtual_viewport_site: Some((node.span, owner.is_adapter())),
                ..scope.clone()
            };
            &viewport_scope
        } else {
            scope
        };
        let children = if child_values.is_empty() {
            self.children(scope, &node.children, depth + 1)?
        } else {
            self.children(
                &Scope {
                    locals: &child_values,
                    theme_links: None,
                    ..scope.child(scope.group.clone())
                },
                &node.children,
                depth + 1,
            )?
        };
        for (path, output, _) in outputs
            .iter()
            .filter(|(_, output, _)| output.source != "root")
        {
            let value = self.part_output_value(&children, output)?;
            self.bind_native_output(
                node.span,
                &identity,
                *path,
                output,
                value,
                &mut controller_outputs,
            )?;
        }
        let portal_opener = if node.flag("@portal-opener") {
            node.prop("anchor")
                .map(|entry| self.read(scope, entry))
                .transpose()?
        } else {
            None
        };
        let mut portal_endpoint =
            super::portal::Endpoint::read(program, node, scope.link_scope, portal_opener)?;
        if let Some(endpoint) = &mut portal_endpoint {
            endpoint.inherit_scopes(
                std::iter::successors(scope.outer, |scope| scope.outer)
                    .map(|scope| scope.link_scope),
            );
        }
        Ok(Desired {
            choreography_site: program.choreography.site(program, node, scope.instance),
            portal_endpoint,
            attachment_endpoint: (!endpoint.handles.is_empty() || endpoint.attachment.is_some())
                .then(|| Box::new(endpoint)),
            node: MountedNode {
                identity,
                owner: scope.instance.filter(|&id| Some(id) != self.root_owner),
                tag: node.tag.clone(),
                span: node.span,
                props,
                rules,
                style,
                forced: None,
                active: Vec::new(),
                effects: None,
                text_edit,
                text_selectable,
                max_string_bytes,
                writes,
                event,
                presence,
                controller_outputs: controller_outputs.into_boxed_slice(),
                button_container: node.tag == "button"
                    && node.children.iter().any(projected_content),
                host_container: virtual_viewport.as_ref().map_or_else(
                    || node.tag == "host_slot" || spec.is_some(),
                    |owner| owner.is_adapter(),
                ),
            },
            instance: scope.local_instance,
            seeds,
            handlers,
            children,
            positional: scope.positional && node.authored_id().is_none(),
            conditional_children: self.conditional_parts != conditional_before,
            link_scope: scope.link_scope,
            public_key,
            has_links,
            virtual_viewport,
            virtual_row: None,
            visual,
        })
    }

    fn element_handlers(
        &mut self,
        scope: &Scope<'_>,
        component: &Scope<'_>,
        node: &Node,
        props: &[Property],
    ) -> Checked<Option<Box<[Handler]>>> {
        let mut handlers = Vec::new();
        for (owner, scope) in
            std::iter::once((node, scope)).chain(component.handlers.iter().copied())
        {
            if owner.tag == "slot" {
                for entry in owner.entries.iter() {
                    let Some(event) = entry.field().strip_prefix("on-") else {
                        continue;
                    };
                    let arg = owner
                        .prop("arg")
                        .map(|arg| self.bind(scope, arg).map(Box::new))
                        .transpose()?;
                    let kind = fret_core::EventKind::named(event);
                    let ops = vec![Operation::Emit {
                        action: self.bind(scope, entry)?,
                        arg,
                        payload_type: None,
                        span: entry.span,
                    }];
                    if self.program.source.native {
                        Handler::append_native(&mut handlers, kind, ops, true, entry.span)?;
                    } else {
                        Handler::append(&mut handlers, kind, ops);
                    }
                }
            }
            for handler in owner
                .children
                .iter()
                .filter(|node| node.tag == "on" && !node.flag("@pack-event"))
            {
                let kind = fret_core::EventKind::named(handler.name()?);
                let ops = self.bind_handler(scope, handler)?;
                if self.program.source.native {
                    Handler::append_native(
                        &mut handlers,
                        kind,
                        ops,
                        owner.flag("merge-props"),
                        handler.span,
                    )?;
                } else {
                    Handler::append(&mut handlers, kind, ops);
                }
            }
        }
        if forwards_rest(node) {
            for &(handler, declaring) in component.pack_handlers {
                let event = fret_core::EventKind::named(handler.name()?);
                let ops = self.bind_operations(declaring, &handler.children)?;
                Handler::append_native(&mut handlers, event, ops, false, handler.span)?;
            }
        }
        self.finish_handlers(props, handlers, node.span)
    }

    fn bind_handler(&mut self, scope: &Scope<'_>, handler: &Node) -> Checked<Vec<Operation>> {
        let Some(name) = handler.text("@event-binder") else {
            return self.bind_operations(scope, &handler.children);
        };
        let ty = self
            .program
            .native_types
            .get(handler.span)
            .ok_or_else(|| invalid(handler.span, "unlinked event payload"))?;
        let instance = scope
            .instance
            .ok_or_else(|| invalid(handler.span, "event payload requires a component instance"))?;
        let key = format_smolstr!("{}:{}:{name}", handler.span.file_id, handler.span.start);
        let path = self.scoped_local(instance, "event-payload", &key, handler.span)?;
        let values = [(name, Expr::Direct(path))];
        let lexical = Scope {
            outer: Some(scope),
            locals: &values,
            ..scope.clone()
        };
        let mut ops = vec![Operation::Payload {
            path,
            ty,
            codec: self.program.native_types.event_codec(handler.span),
            span: handler.span,
        }];
        ops.extend(self.bind_operations(&lexical, &handler.children)?);
        Ok(ops)
    }

    fn bind_operations(
        &mut self,
        scope: &Scope<'_>,
        operations: &[Node],
    ) -> Checked<Vec<Operation>> {
        let mut bindings = Vec::new();
        let mut bound = Vec::new();
        for op in operations {
            let lexical = Scope {
                outer: Some(scope),
                locals: &bindings,
                ..scope.clone()
            };
            if op.tag == "emit"
                && let PropExpr::NativeExpression(action) = &op.require_arg(0)?.value
                && let Some(event) = action.strip_prefix("self::")
            {
                let component = scope
                    .component
                    .ok_or_else(|| invalid(op.span, "template event requires a component"))?;
                let declaration = self
                    .program
                    .template(component, op.span)?
                    .iter()
                    .find(|node| node.tag == "event" && node.name().ok() == Some(event))
                    .ok_or_else(|| invalid(op.span, format!("unknown template event `{event}`")))?;
                let handler = scope.component_event.and_then(|(call, caller)| {
                    call.children
                        .iter()
                        .find(|node| node.tag == "on" && node.name().ok() == Some(event))
                        .map(|handler| (handler, caller))
                });
                let binder = handler.and_then(|(handler, _)| handler.text("@event-binder"));
                let path = if let Some(binder) = binder {
                    let instance = scope.instance.ok_or_else(|| {
                        invalid(op.span, "event payload requires a component instance")
                    })?;
                    let key = format_smolstr!("{}:{}:{binder}", op.span.file_id, op.span.start);
                    Some(self.scoped_local(instance, "event-payload", &key, op.span)?)
                } else {
                    None
                };
                if let Some(ty) = self.program.native_types.get(declaration.span) {
                    let entry = op
                        .prop("arg")
                        .ok_or_else(|| invalid(op.span, "template event requires a payload"))?;
                    let value = self.bind(&lexical, entry)?;
                    bound.push(Operation::ForwardPayload {
                        path,
                        ty,
                        value,
                        span: op.span,
                    });
                }
                if let Some((handler, caller)) = handler {
                    if let Some((binder, path)) = binder.zip(path) {
                        let payload = [(binder, Expr::Direct(path))];
                        let handler_scope = Scope {
                            outer: Some(caller),
                            locals: &payload,
                            ..caller.clone()
                        };
                        bound.extend(self.bind_operations(&handler_scope, &handler.children)?);
                    } else {
                        bound.extend(self.bind_operations(caller, &handler.children)?);
                    }
                }
                continue;
            }
            let result = match op.tag.as_str() {
                "let" => {
                    let name = op.name()?;
                    let value = self.bind(&lexical, op.require_arg(1)?)?;
                    let instance = scope.instance.ok_or_else(|| {
                        invalid(op.span, "handler let requires a component instance")
                    })?;
                    let key = format_smolstr!("{}:{}:{name}", op.span.file_id, op.span.start);
                    let path = self.scoped_local(instance, "handler-let", &key, op.span)?;
                    bindings.push((name, Expr::Direct(path)));
                    Operation::Let {
                        path,
                        value,
                        span: op.span,
                    }
                }
                "set" | "write-intent" => {
                    let entry = events::target(op)?;
                    let target = entry.need(
                        self.bind(&lexical, &entry)?.path_access(),
                        "event target must resolve to a writable path",
                    )?;
                    self.check_write(target.base, entry.span)?;
                    Operation::Set {
                        target,
                        value: self.bind(&lexical, op.require_arg(1)?)?,
                        span: op.span,
                        host_intent: self
                            .program
                            .source
                            .native
                            .then_some(op.tag == "write-intent"),
                    }
                }
                "event-if" => Operation::If {
                    test: self.bind(&lexical, op.require_arg(0)?)?,
                    yes: self.bind_operations(
                        &lexical,
                        op.children.first().map_or(&[], |arm| &arm.children),
                    )?,
                    no: self.bind_operations(
                        &lexical,
                        op.children.get(1).map_or(&[], |arm| &arm.children),
                    )?,
                    span: op.span,
                },
                _ => Operation::Emit {
                    action: self.bind(&lexical, op.require_arg(0)?)?,
                    arg: op
                        .prop("arg")
                        .map(|entry| self.bind(&lexical, entry).map(Box::new))
                        .transpose()?,
                    payload_type: self.program.native_types.get(op.span),
                    span: op.span,
                },
            };
            bound.push(result);
        }
        Ok(bound)
    }
    fn finish_handlers(
        &mut self,
        props: &[Property],
        mut handlers: Vec<Handler>,
        node_span: Span,
    ) -> Checked<Option<Box<[Handler]>>> {
        let arg = props.iter().find(|Property(name, ..)| name == "arg");
        let dynamic_arg = arg.is_some_and(|Property(_, value, _)| {
            self.program.sandbox.is_some() && matches!(value, PropertyValue::Bound(_))
                || self.store.reads_mount_input(&handler_value(value))
        });
        for Property(name, value, _) in props {
            if let Some(event) = name.strip_prefix("on-")
                && (dynamic_arg || self.store.reads_mount_input(&handler_value(value)))
            {
                let event = fret_core::EventKind::named(event);
                if !handlers.iter().any(|handler| handler.event == event) {
                    handlers.push(Handler {
                        event,
                        blocks: SmallVec::new(),
                        action_target: None,
                    });
                }
            }
        }
        if handlers.is_empty() {
            return Ok(None);
        }
        let limits = self
            .program
            .sandbox
            .as_ref()
            .map_or_else(SandboxLimits::default, |sandbox| sandbox.policy.limits);
        for handler in &mut handlers {
            if let Some(Property(_, value, span)) = props.iter().find(|Property(name, ..)| {
                name.strip_prefix("on-")
                    .is_some_and(|event| fret_core::EventKind::named(event) == handler.event)
            }) {
                handler.blocks.insert(
                    0,
                    vec![Operation::Emit {
                        action: handler_value(value),
                        arg: arg.map(|Property(_, value, _)| Box::new(handler_value(value))),
                        payload_type: None,
                        span: span.unwrap_or(node_span),
                    }],
                );
            }
            limits.check(
                SandboxLimit::EventOps,
                handler.blocks.iter().map(Vec::len).sum(),
                node_span,
            )?;
        }
        if self.program.source.native {
            for handler in &handlers {
                handler.validate_public_effects(self.store)?;
            }
            handlers.retain_mut(|handler| self.handler_available(handler));
        }
        Ok((!handlers.is_empty()).then(|| handlers.into_boxed_slice()))
    }

    fn handler_available(&mut self, handler: &mut Handler) -> bool {
        let [block] = handler.blocks.as_slice() else {
            return true;
        };
        let (binder, action, span) = match block.as_slice() {
            [Operation::Emit { action, span, .. }] => (None, action, *span),
            [
                Operation::Payload { path, .. },
                Operation::Emit { action, span, .. },
            ] => (Some(*path), action, *span),
            _ => return true,
        };
        if !self.store.reads_mount_input(action)
            && !action.dependencies().any(|path| {
                Some(path) == binder || self.store.privacy(path) == Some(crate::PathPrivacy::Secret)
            })
        {
            self.watched.extend(action.dependencies());
            handler.action_target = self
                .evaluate(action, span)
                .ok()
                .filter(|action| *action != UiValue::Null && action.as_str() != Some(""));
            return handler.action_target.is_some();
        }
        true
    }
    accessors! {
        fn check_edge_bindings<'a>(&mut self, props: impl IntoIterator<Item = &'a Property>) -> Checked<()> = {
            let mut cost: FxHashMap<&str, (usize, usize)> = FxHashMap::default();
            for Property(name, value, span) in props {
                let PropertyValue::Bound(expr) = value else { continue; };
                let span = span.unwrap_or_default();
                if name == "border-width" { continue; }
                let Some((_, targets)) = edge_targets(name) else { continue; };
                let ops = match expr { BindingExpr::Direct(_) => 1, BindingExpr::Expr(expr) => expr.op_count(&mut |_| 1) } + 1;
                for (i, (_, side, _)) in targets.enumerate() {
                    if i != 0 { self.count_binding(span)?; }
                    let (total, depth) = cost.entry(side).or_insert((1, 0));
                    *total += ops;
                    *depth += 1;
                    self.program.check_limit(SandboxLimit::ExprOps, *total, span)?;
                    self.program.check_limit(SandboxLimit::Depth, *depth, span)?;
                }
            }
            Ok(())
        };
        fn property(&mut self, scope: &Scope<'_>, name: &str, entry: &Entry, (tag, spec): (&str, TagSpec), fallback: Option<&str>, (binding, override_value): (bool, Option<Expr>)) -> Checked<PropertyValue> = {
            if name == "@focus-unavailable" || super::configuration::focus_link(name)
                && matches!(&entry.value, Literal(UiValue::Object(reference)) if reference.contains_key("@node-ref"))
            {
                return Ok(PropertyValue::Literal(entry.literal().expect("static focus topology")));
            }
            validate_authored_property(name, entry.span, spec)?;
            if let Asset(reference) = &entry.value {
                let uri = self.program.source.asset_uri(entry.span, reference)?;
                if matches!(name, "texture" | "fallback-texture" | "material") {
                    self.program.check_limit(SandboxLimit::ExprOps, 1, entry.span)?;
                    self.count_binding(entry.span)?;
                    let path = self.program.intern(self.store, None, &binding_path(&uri), PathOrigin::Asset, entry.span)?;
                    return Ok(PropertyValue::Bound(BindingExpr::Direct(path)));
                }
                return Ok(PropertyValue::Literal(UiValue::Str(uri.as_str().into())));
            }
            let schema = PropSchema::lookup(tag, name).kind;
            let schema_kind = schema.value_kind().or_else(|| matches!(name, "translate-z" | "perspective").then_some(ValueKind::Length));
            let custom_kind = spec.and_then(|spec| spec.kind(name));
            let constant = if let Some(expr) = &override_value { expr.constant().cloned() }
                else { self.program.expression(entry).and_then(Expr::constant).cloned().or_else(|| entry.literal()) };
            let value = if let Some(value) = constant {
                value
            } else {
                let mut expr = match override_value { Some(expr) => expr, None => self.bind(scope, entry)? };
                if binding
                    && let Some(PathAccess { base, channel: Some(channel) }) = expr.path_access() {
                    let id = entry.need(self.store.project_channel(base, channel), "unavailable vector binding")?;
                    expr = Expr::Direct(id);
                }
                expr.set_fallback(fallback);
                if expr.dependencies().next().is_some() || expr.self_metrics() != 0 {
                    if let Some(kind) = custom_kind.or(schema_kind) {
                        expr = expr.coerce(kind);
                    }
                    return Ok(PropertyValue::Bound(expr.into()));
                }
                match self.evaluate(&expr, entry.span) {
                    Err(issue) if self.program.source.native && presentation_fault_fallback(tag, name)
                        && matches!(issue.kind, crate::ValidationKind::Arithmetic(_)) =>
                        return Ok(PropertyValue::Bound(expr.into())),
                    result => result?,
                }
            };
            if (tag, name) == ("render-slot", "id") {
                validate_render_slot_id(&value, entry.span)?;
            }
            let declared = spec.and_then(|spec| spec.property(name)).map_or(schema, |prop| prop.kind);
            if let PropType::Enum(values) = declared && !super::validation::valid_enum_value(name, values, &value) {
                let detail = value.as_str().map_or_else(String::new, |value| format!(" `{value}`"));
                return Err(invalid(entry.span, format!("invalid `{name}` value{detail}")).into());
            }
            let value = match custom_kind {
                Some(kind) => coerce_kind(value, kind),
                None => {
                    let value = if let Some(kind) = schema_kind.filter(|_| value.as_str().is_some()) { coerce_kind(value, kind) }
                    else if !matches!(entry.value, Literal(_)) && typed_property(name) { parse_literal(&value).unwrap_or(value) }
                    else { value };
                    if !valid_authored_value(name, &value) {
                        return Err(invalid(entry.span, format!("invalid `{name}` value")).into());
                    }
                    value
                }
            };
            Ok(PropertyValue::Literal(value))
        };
    }
}

pub(super) fn presentation_fault_fallback(tag: &str, name: &str) -> bool {
    use crate::schema::PropertyEffect::{A11y, Hit, Layout, Paint};
    let (effects, _) = crate::schema::effective::property_effects(tag, name);
    !effects.is_empty()
        && effects
            .iter()
            .all(|effect| matches!(effect, A11y | Hit | Layout | Paint))
}

impl<'a> Expansion<'a> {
    pub(super) fn new(
        program: &'a CompiledModule,
        store: &'a mut DataStore,
        namespace: &'a MountId,
        themes: &'a [SmolStr],
        surface: (TreeId, NodeId),
    ) -> Self {
        Self {
            program,
            store,
            namespace,
            themes,
            surface,
            watched: FxHashSet::default(),
            watched_rows: FxHashSet::default(),
            rtl: false,
            scoped_tokens: FxHashSet::default(),
            theme_tokens: ThemeTokens::default(),
            visits: 0,
            bindings: 0,
            attribute_owners: 0,
            link_scope: 0,
            has_links: false,
            conditional_parts: 0,
            slot_outputs: FxHashMap::default(),
            active_slot_probes: FxHashSet::default(),
            measuring_output: None,
            virtual_adapters: None,
            instances: Instances::default(),
            previous_instances: None,
            root_owner: None,
            root_theme: ThemeScope::default(),
            state_defaults: StateDefaults::New,
            choreography: Vec::new(),
        }
    }
}

pub(super) fn declaration_kind(node: &Node) -> Option<ValueKind> {
    match node.text("type").map(|kind| kind.trim_end_matches('?')) {
        Some("any") => None,
        Some("action") => Some(ValueKind::Str),
        Some(kind) => ValueKind::named(kind),
        None => node
            .arg(1)
            .or_else(|| node.prop("default"))
            .and_then(Entry::literal)
            .map(|value| ValueKind::from(&value)),
    }
}

fn parameter_value(param: Option<&Node>, value: Expr) -> Expr {
    if param
        .and_then(|param| param.text("type"))
        .map(|kind| kind.trim_end_matches('?'))
        .and_then(ValueKind::named)
        == Some(ValueKind::F64)
    {
        value.coerce(ValueKind::F64)
    } else {
        value
    }
}

fn authored_kind(node: &Node) -> Option<LocalKind> {
    let name = node.text("type")?;
    Some(LocalKind {
        kind: declaration_kind(node)?,
        nullable: name == "action" || name.ends_with('?'),
    })
}

pub(super) fn is_rest_marker(entry: &Entry) -> bool {
    entry.name.is_none() && entry.as_str() == Some("...rest")
}

fn attachment_handle(scope: &Scope<'_>, node: &Node) -> Option<super::attachments::Handle> {
    Some(super::attachments::Handle(
        scope.link_scope,
        node.text("@handle")?.into(),
    ))
}

fn attachment_from(scope: &Scope<'_>, node: &Node) -> Option<super::attachments::Attachment> {
    Some(super::attachments::Attachment {
        target: super::attachments::Handle(scope.link_scope, node.text("@attach-target")?.into()),
        route: node.text("@attach-route").map(Into::into),
        span: node.span,
    })
}

pub(super) fn native_node_metadata(field: &str) -> bool {
    super::portal::metadata(field)
        || field.starts_with("@export-part:")
        || field.starts_with("@fact:")
        || matches!(
            field,
            "@handle" | "@anchor" | "@site-key" | "@derived-key" | "@type" | "@index" | "@pattern"
        )
        || matches!(
            field,
            "@container-axis"
                | "@virtual-adapter"
                | "@virtual-when"
                | "@virtual-frozen-rows"
                | "@virtual-frozen-cols"
                | "@attach-target"
                | "@attach-route"
        )
}

pub(super) fn forwards_rest(node: &Node) -> bool {
    node.entries.iter().any(is_rest_marker)
        || matches!(node.tag.as_str(), "if" | "else-if" | "else" | "match")
            && node.children.iter().any(forwards_rest)
}

pub(super) fn native_pack(entry: &Entry) -> bool {
    entry
        .annotation
        .as_deref()
        .is_some_and(|annotation| annotation.starts_with("@native-pack:"))
}

fn command_context_name(field: &str) -> Option<&str> {
    crate::schema::context_slot_key(field).map(|key| key.strip_prefix("@mask:").unwrap_or(key))
}

pub(super) fn projected_content(node: &Node) -> bool {
    !matches!(
        node.tag.as_str(),
        "param"
            | "state"
            | "computed"
            | "out"
            | "let"
            | "event"
            | "provide"
            | "consume"
            | "on"
            | "tokens"
            | "@choreography"
            | "style"
    )
}

pub(super) fn slot_arguments(node: &Node) -> impl Iterator<Item = &Entry> {
    node.entries
        .iter()
        .filter(|entry| !node.flag("merge-props") && entry.field() != "part")
}

pub(super) fn slot_alias<'a>(slot: Option<&'a Node>, name: &'a str) -> &'a str {
    slot.and_then(|slot| {
        slot.entries
            .iter()
            .find(|entry| entry.field().strip_prefix("@slot-import:") == Some(name))
    })
    .and_then(Entry::as_str)
    .unwrap_or(name)
}

fn forward_mode(entry: &Entry) -> Option<(bool, Option<fret_core::CommitPolicy>)> {
    let (omitted, policy) = entry
        .annotation
        .as_deref()?
        .strip_prefix("@forward:")?
        .split_once(':')?;
    Some((omitted == "default", commit_policy(policy)))
}

pub(super) fn writable_provider(node: &Node) -> Result<Entry> {
    let mut entry = node.require_arg(1)?.clone();
    entry.name = Some("bind:value".into());
    Ok(entry)
}

fn handler_value(value: &PropertyValue) -> Expr {
    match value {
        PropertyValue::Literal(value) => Expr::literal(value.clone()),
        PropertyValue::Bound(BindingExpr::Direct(path)) => Expr::Direct(*path),
        PropertyValue::Bound(BindingExpr::Expr(expr)) => (**expr).clone(),
        PropertyValue::Declaration(..) => Expr::literal(Null),
    }
}

pub(super) fn projected_slot<'a>(
    nodes: &'a [Node],
    name: &str,
    empty_fallback: bool,
) -> Option<(&'a [Node], Option<&'a Node>)> {
    if let Some(slot) = nodes
        .iter()
        .find(|node| node.slot_input() && node.name().ok() == Some(name))
    {
        return (!empty_fallback
            || slot.flag("@slot-relay")
            || slot.children.iter().any(projected_content))
        .then_some((&slot.children, Some(slot)));
    }
    (name == "default"
        && nodes
            .iter()
            .any(|node| !node.slot_input() && projected_content(node)))
    .then_some((nodes, None))
}

pub(super) type CallProperty<'a, T> = (&'a str, &'a Entry, T);
pub(super) type PropertyWinner<'a, T> = (&'a str, bool, &'a Entry, T);

// Preserve the authored field and scope of each winner. Tag-specific aliases are
// resolved only when a forwarded argument reaches an element.
pub(super) fn argument_winners<'a, T>(
    declarations: impl IntoIterator<Item = T>,
    field: impl Fn(&T) -> &'a str,
) -> SmallVec<[T; 4]> {
    let mut winners = SmallVec::new();
    for declaration in declarations {
        let name = parameter_name(field(&declaration));
        winners.retain(|earlier| parameter_name(field(earlier)) != name);
        winners.push(declaration);
    }
    winners
}

pub(super) fn call_properties<'a, T: Copy + 'a>(
    node: &'a Node,
    scope: T,
    forwarded: &'a [CallProperty<'a, T>],
    caller_class: Option<(&'a Entry, T)>,
) -> impl Iterator<Item = CallProperty<'a, T>> {
    let own = node.entries.iter().filter_map(move |entry| {
        let field = entry.field();
        if native_pack(entry) || command_context_name(field).is_some() {
            return None;
        }
        let name =
            use_argument(entry).or_else(|| matches!(field, "id" | "key").then_some(field))?;
        Some((name, entry, scope))
    });
    let pass_rest = forwards_rest(node);
    let rest = forwarded.iter().copied().filter(move |_| pass_rest);
    let class = caller_class
        .filter(|_| pass_rest)
        .map(|(entry, scope)| ("class", entry, scope));
    argument_winners(own.chain(rest).chain(class), |(name, ..)| *name).into_iter()
}

pub(super) fn element_declarations<'a, T: Copy>(
    node: &'a Node,
    scope: T,
    forwarded: &'a [CallProperty<'a, T>],
    caller_classes: &[(&'a Entry, T)],
    merged: &[CallProperty<'a, T>],
) -> SmallVec<[PropertyWinner<'a, T>; 12]> {
    let inline = node
        .entries
        .iter()
        .map(|entry| (entry.field(), entry, scope));
    let rest = forwarded.iter().copied().filter(|(name, ..)| {
        forwards_rest(node) && (node.tag != "render-slot" || parameter_name(name) != "id")
    });
    let caller_classes = caller_classes
        .iter()
        .map(|&(entry, scope)| ("@caller-class", entry, scope));
    let merged = merged
        .iter()
        .copied()
        .filter(|(field, ..)| !field.starts_with("on-"));
    property_winners(
        &node.tag,
        merged.chain(inline).chain(rest).chain(caller_classes),
    )
}

pub(super) fn selector_key<'a, T>(
    node: &'a Node,
    properties: &[PropertyWinner<'a, T>],
) -> Option<&'a str> {
    // A root without an authored key can use a forwarded literal for selector matching.
    let text = |field| {
        let (_, _, entry, _) = properties.iter().find(|(name, ..)| *name == field)?;
        entry.as_str()
    };
    node.authored_id()
        .or_else(|| (node.tag != "render-slot").then(|| text("id")).flatten())
        .or_else(|| text("key"))
}

pub(super) fn property_winners<'a, T>(
    tag: &str,
    declarations: impl IntoIterator<Item = (&'a str, &'a Entry, T)>,
) -> SmallVec<[PropertyWinner<'a, T>; 12]> {
    let mut winners = SmallVec::<[PropertyWinner<'a, T>; 12]>::new();
    for (field, entry, scope) in declarations {
        if !is_rest_marker(entry) {
            let (property, binding) = prop_name(tag, field);
            if !matches!(property, "class" | "@caller-class") {
                winners.retain(|(earlier, ..)| *earlier != property);
            }
            winners.push((property, binding, entry, scope));
        }
    }
    winners
}

fn validate_flow_keys(nodes: &[Node]) -> Result<()> {
    let mut keys = FxHashSet::default();
    for node in nodes.iter().filter(|node| is_flow(&node.tag)) {
        if let Some(key) = node.key() {
            node.span
                .ensure(keys.insert(key), "duplicate sibling flow id")?;
        }
    }
    Ok(())
}

fn loop_index(native: bool, node: &Node) -> Option<&str> {
    if native {
        node.text("@index")
    } else {
        Some("index")
    }
}
