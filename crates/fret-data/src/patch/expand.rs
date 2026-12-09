use std::sync::Arc;

use fret_core::text::TextEditConfig;
use fret_core::{CommitPolicy, NodeId, TreeId, WriteBinding};
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;
use smol_str::{SmolStr, format_smolstr};

use super::configuration::configuration_link;
use super::events::{self, EmitPayload, Handler, MatchArm, Operation, PayloadBindings};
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
use crate::asset::{ModuleNames, SymbolKind, binding_path};
use crate::blueprint::{
    BlueprintEntry as Entry, BlueprintManifest, BlueprintNode as Node, Parsed as Result, PropExpr,
    SourceSpan as Span, SpanCheck, UiBlueprint, call_root_property, commit_policy, fail, invalid,
    need, parameter_name, path_head, typed_property, use_argument,
};
use crate::expr::{
    CompiledExpr as Expr, ExprOptions, ExprType, NodeRefEpoch, PathAccess, PatternCase,
    VectorChannel,
};
use crate::lowering::types::{
    ContextId, SPECIALIZED_TEMPLATE, TypeId, context_id, template_origin,
};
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
use PropExpr::{Asset, Literal, Token, WriteTarget};
use UiValue::{Bool, List, Null};

mod slot_output;
pub(super) mod value_outputs;
mod virtual_loop;

type TagSpec = Option<CustomTagSpec>;
type HandlerLocals<'a> = SmallVec<[(&'a str, Expr); 4]>;

struct PreparedElement {
    desired: Desired,
    child_values: SmallVec<[(&'static str, Expr); 1]>,
    anchor_wrapper: Option<bool>,
    part_outputs: Vec<(PathId, crate::schema::OutputDescriptor, Option<String>)>,
}

/// Columns for a repeated, store-independent subtree in authored preorder.
/// The source already carries the topology. Each retained node still gets its
/// own identity, style state and cascade subscriptions.
#[derive(Default)]
struct RowArchetype<'a> {
    nodes: Vec<RowArchetypeNode>,
    properties: Vec<Property>,
    cascades: Vec<RowCascade<'a>>,
}

struct RowArchetypeNode {
    ordinal: usize,
    properties: std::ops::Range<usize>,
    cascades: std::ops::Range<usize>,
    style: NodeStyleState,
    text_selectable: bool,
}

struct RowCascade<'a> {
    rule: &'a Rule,
    selector: Arc<super::style::Selector>,
    properties: std::ops::Range<usize>,
}

fn row_archetype_property(name: &str) -> bool {
    matches!(
        name,
        "class"
            | "value"
            | "color"
            | "background"
            | "text-color"
            | "font-size"
            | "font-weight"
            | "width"
            | "height"
            | "min-width"
            | "min-height"
            | "max-width"
            | "max-height"
            | "flex-direction"
            | "align-items"
            | "justify-content"
            | "gap"
            | "padding"
            | "margin"
    )
}

fn row_archetype_nodes(nodes: &[Node], remaining: &mut usize) -> bool {
    nodes.iter().all(|node| {
        if *remaining == 0 || !matches!(node.tag.as_str(), "box" | "text") {
            return false;
        }
        *remaining -= 1;
        node.entries.iter().all(|entry| {
            (row_archetype_property(entry.field())
                || matches!(entry.field(), "@derived-key" | "@site-key"))
                && matches!(entry.value, Literal(_))
        }) && row_archetype_nodes(&node.children, remaining)
    })
}

#[derive(Clone, Default)]
struct CompileScope<'a> {
    template_depth: Option<usize>,
    validate: bool,
    locals: SmallVec<[&'a str; 4]>,
    captures: SmallVec<[usize; 4]>,
    kinds: FxHashMap<&'a str, ValueKind>,
    nullable: FxHashSet<&'a str>,
    loops: SmallVec<[(&'a str, &'a Node); 2]>,
}

impl<'a> CompileScope<'a> {
    fn push_capture(&mut self, name: &'a str) {
        self.captures.push(self.locals.len());
        self.locals.push(name);
    }

    fn is_capture(&self, path: &str) -> bool {
        let name = path_head(path);
        self.locals
            .iter()
            .rposition(|local| *local == name)
            .is_some_and(|index| self.captures.contains(&index))
    }

    fn capture(&mut self, name: &'a str, ty: Option<ExprType>) {
        self.push_capture(name);
        self.loops.retain(|(item, _)| *item != name);
        self.kinds
            .insert(name, ty.map_or(ValueKind::Null, |ty| ty.kind));
        self.nullable.remove(name);
        if ty.is_some_and(|ty| ty.nullable) {
            self.nullable.insert(name);
        }
    }
}

pub(crate) fn extract_manifest(
    source: &UiBlueprint,
    tags: &[CustomTagSpec],
) -> Result<BlueprintManifest> {
    let mut linked = source.clone();
    let type_tables = crate::lowering::types::link(&mut linked, tags)?;
    let source = Arc::new(linked);
    let mut program = CompiledModule {
        type_tables,
        custom_tags: tags.to_vec(),
        source: Arc::clone(&source),
        ..Default::default()
    };
    program.index_declarations(&source, false)?;
    for (index, node) in source.declarations.iter().enumerate() {
        if node.tag == "template" {
            program.compile_body(&source, &node.children, index, 1, false)?;
        } else {
            program.compile_declaration(&source, node, index, false)?;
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
        self.visible = crate::asset::visibility(source).into();
        let template_names = ModuleNames::index(source, "template")?;
        let mut by_span = FxHashMap::default();
        self.manifest
            .bodies
            .reserve_exact(source.declarations.len());
        for (index, node) in source.declarations.iter().enumerate() {
            if node.tag == "extern"
                && let Some(alias) = &node.require_arg(0)?.annotation
            {
                let old = self
                    .extern_aliases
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
                let name = if authored.starts_with(SPECIALIZED_TEMPLATE) {
                    authored.into()
                } else {
                    let canonical = template_names.declaration(source, node)?;
                    if file == 0
                        || source.module_scope(0).is_none_or(|root| {
                            root.resolve(SymbolKind::Template, &canonical)
                                .is_some_and(|symbol| symbol.span == node.span)
                        })
                    {
                        canonical
                    } else {
                        format_smolstr!("@{file}::{authored}")
                    }
                };
                self.named_templates
                    .insert((file, authored.into()), name.clone());
                by_span.insert(node.span, name.clone());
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
        for (file, scope) in source.module_scopes.iter().enumerate() {
            for (alias, symbol) in scope.bindings(SymbolKind::Template) {
                if let Some(name) = by_span.get(&symbol.span) {
                    self.named_templates
                        .insert((file as u32, alias.clone()), name.clone());
                }
            }
        }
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
        if reference.starts_with(SPECIALIZED_TEMPLATE) {
            return reference.into();
        }
        let key = (file, SmolStr::new(reference));
        if let Some(name) = self.named_templates.get(&key) {
            return name.clone();
        }
        // An unresolved key can never select a private declaration from another file.
        format_smolstr!("@{file}::{reference}")
    }

    /// Whether the named template is callable as an entry from the root document.
    pub fn is_entry_template(&self, name: &str) -> bool {
        self.entry_template_name(name).is_some()
    }

    pub(super) fn entry_template_name(&self, name: &str) -> Option<&str> {
        if name.starts_with(SPECIALIZED_TEMPLATE) {
            return None;
        }
        if self.source.module_scope(0).is_some() {
            return self
                .named_templates
                .get(&(0, name.into()))
                .map(SmolStr::as_str);
        }
        self.templates
            .get_key_value(name)
            .map(|(name, _)| name.as_str())
    }

    pub(super) fn scoped_entry_template_name(&self, file: u32, reference: &str) -> Option<&str> {
        let index = self.scoped_template_index(file, reference)?;
        self.named_templates
            .get_key_value(&(0, reference.into()))
            .filter(|(_, name)| self.templates.get(*name).and_then(Template::index) == Some(index))
            .map(|((_, spelling), _)| spelling.as_str())
            .or_else(|| {
                self.entry_template_spellings
                    .get(&index)
                    .map(SmolStr::as_str)
            })
    }

    pub(super) fn scoped_template_index(&self, file: u32, reference: &str) -> Option<usize> {
        let name = self.named_templates.get(&(file, reference.into()))?;
        self.templates.get(name)?.index()
    }

    pub(super) fn lower(
        mut source: Arc<UiBlueprint>,
        custom_tags: &[CustomTagSpec],
        sandbox: Option<Sandbox>,
        entry_template: Option<&str>,
    ) -> Checked<Self> {
        super::validation::validate_control_descriptors(custom_tags)?;
        let authored_source = Some(source.clone());
        let type_tables = crate::lowering::types::link(Arc::make_mut(&mut source), custom_tags)?;
        Self::lower_linked(
            source,
            authored_source,
            custom_tags,
            sandbox,
            entry_template,
            Self {
                type_tables: Arc::clone(&type_tables),
                ..Self::default()
            },
        )
        .map_err(|mut error| {
            error.span = type_tables.authored_span(error.span);
            if let crate::sandbox::ValidationKind::ControlAttachment(attachment) = &mut error.kind {
                attachment.span = type_tables.authored_span(attachment.span);
            }
            error
        })
    }

    pub(super) fn lower_linked(
        source: Arc<UiBlueprint>,
        authored_source: Option<Arc<UiBlueprint>>,
        custom_tags: &[CustomTagSpec],
        sandbox: Option<Sandbox>,
        entry_template: Option<&str>,
        seed: Self,
    ) -> Checked<Self> {
        let layers = layer_order(&source)?;
        let mut program = Self {
            source: source.clone(),
            authored_source,
            sandbox,
            custom_tags: custom_tags.to_vec(),
            ..seed
        };
        program.index_declarations(&source, true)?;
        let keyframes = motion::keyframes(&source, program.sandbox.as_ref())?;
        let theme_names = ModuleNames::index(&source, "theme")?;
        program.link_theme_references(&source, &theme_names)?;
        {
            if let Some(sandbox) = &program.sandbox {
                sandbox.validate_source(
                    &source,
                    custom_tags,
                    entry_template,
                    Some(&|node| {
                        let name = program.template_name(node.span.file_id, &node.tag);
                        program.templates.contains_key(&name)
                    }),
                )?;
            }
            program.attachments = super::attachments::Topology::compile(&program)?;
            program.parts = super::parts::PublicParts::compile(&program)?;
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
                    let name = theme_names.declaration(&source, node)?;
                    program.theme_declarations.insert(node.span, name.clone());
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
                    program.definitions.push(Definition {
                        name: path,
                        entry: entry.clone(),
                        computed,
                        kind: authored_kind(node),
                        linked: program.type_tables.get(node.span),
                    });
                }
                "extern" => {
                    let entry = node.require_arg(1)?;
                    let kind = if entry.as_str() == Some("any") {
                        ValueKind::Null
                    } else if entry.as_str() == Some("action") {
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
                        secret: node.prop("@secret").is_some(),
                        codec: Some(node.text("@codec"))
                            .flatten()
                            .and_then(crate::action_wire::WireCodec::named),
                        nullable: node.prop("@nullable").is_some(),
                        linked: program.type_tables.get(node.span),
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
                    {
                        let signature = crate::action_wire::ActionSignature::from_node(
                            node,
                            program.type_tables.get(node.span),
                        )?;
                        match program.action_signatures.entry(node.name()?.into()) {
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
                "import" | "keyframes" | "@enum" | "@struct" | "@style-facts" | "@alias"
                | "@const" | "@fn" | "@context" => {}
                _ => return Err(invalid(node.span, "unknown top-level declaration").into()),
            }
        }
        {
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
        program.has_compositing = has_compositing(&source.declarations);
        for ((file, alias), name) in &program.named_templates {
            if *file != 0 {
                continue;
            }
            if let Some(index) = program.templates.get(name).and_then(Template::index) {
                program
                    .entry_template_spellings
                    .entry(index)
                    .and_modify(|previous| {
                        if alias < previous {
                            previous.clone_from(alias);
                        }
                    })
                    .or_insert_with(|| alias.clone());
                if alias != name {
                    program
                        .templates
                        .insert(alias.clone(), Template::Compiled(index));
                }
            }
        }
        program.validate_token_imports()?;
        program.link_cascade()?;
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
            WriteTarget(text) => (ExprMode::Target, text),
            PropExpr::Expression(text) => (ExprMode::Value, text),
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
            "import"
                | "@enum"
                | "@struct"
                | "@style-facts"
                | "@alias"
                | "@const"
                | "@fn"
                | "@context"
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
        }
        validate_flow_keys(nodes)?;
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
                        if local.contains(name) {
                            return extern_declarations
                                .get(name)
                                .map(|(contract, _)| contract.kind);
                        }
                        path_kinds.get(name).copied()
                    })
                };
                let mut prompt_actions = FxHashMap::default();
                let expr = {
                    let extern_aliases = &self.extern_aliases;
                    let file = entry.span.file_id;
                    let lookup = |name: &str| extern_aliases.get(&(file, SmolStr::new(name)));
                    let declared = |name: &str| {
                        if let Some(kind) = scope.kinds.get(name) {
                            return (*kind != ValueKind::Null)
                                .then(|| ExprType::new(*kind, scope.nullable.contains(name)));
                        }
                        if let Some((contract, _)) =
                            self.externs.get(lookup(name).map_or(name, SmolStr::as_str))
                        {
                            return Some(ExprType::new(contract.kind, contract.nullable));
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
                            return Some(ExprType::new(kind.kind, kind.nullable));
                        }
                        known(name)
                            .filter(|kind| *kind != ValueKind::Null)
                            .map(|kind| ExprType::new(kind, false))
                    };
                    let mut options = ExprOptions {
                        localization: self.source.localization.get(&file).map(Arc::as_ref),
                        ..ExprOptions::default()
                    };
                    if let Some(sandbox) = &self.sandbox {
                        options.max_filter_items = sandbox.policy.limits.max_for_items;
                        options.max_filter_bytes = sandbox.policy.limits.max_string_bytes;
                    }
                    self.type_tables
                        .compile_entry(
                            entry,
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
                                if matches!(mode, ExprMode::Value)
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
                            &scope.locals,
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
                let expr = &self.expressions[&key];
                entry.span.ensure(
                    !expr.uses_structured_rich_text(),
                    "structured rich text requires a rich_text consumer",
                )?;
                let mut inline = false;
                expr.visit_localizations(|call| inline |= call.inline_count != 0);
                entry
                    .span
                    .ensure(!inline, "inline localization requires a rich_text consumer")?;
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
        if self.local.contains(name) {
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
        let capture_count = scope.captures.len();
        for op in operations {
            let check_reads = |program: &Self, entry: &Entry, writes: &FxHashSet<_>| {
                entry.span.ensure(
                    program.expression(entry).is_none_or(|expr| {
                        expr.dependencies().all(|path| {
                            !writes.contains(&path)
                                || program
                                    .symbols
                                    .resolve(path)
                                    .is_some_and(|name| scope.is_capture(name))
                        })
                    }),
                    "handler reads a host path after writing it",
                )
            };
            match op.tag.as_str() {
                "let" => {
                    let value = op.require_arg(1)?;
                    self.compile_entry(value, scope)?;
                    check_reads(self, value, writes)?;
                    body.entry(self, source, value, &scope.locals, None)?;
                    let name = op.name()?;
                    if name != "_" {
                        scope.push_capture(name);
                    }
                }
                "event-if" | "event-match" => {
                    let is_match = op.tag == "event-match";
                    let tests = if is_match {
                        match_tests(op).collect::<SmallVec<[_; 8]>>()
                    } else {
                        smallvec::smallvec![op.require_arg(0)?]
                    };
                    for test in tests {
                        self.compile_entry(test, scope)?;
                        check_reads(self, test, writes)?;
                        body.entry(self, source, test, &scope.locals, None)?;
                    }
                    let original = writes.clone();
                    for branch in &op.children {
                        let mut selected = original.clone();
                        let mut arm_scope = scope.clone();
                        if is_match {
                            self.compile_pattern_scope(branch, &mut arm_scope)?;
                        }
                        self.compile_operations(
                            source,
                            body,
                            &mut arm_scope,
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
                    if let Some(access) = access {
                        let name = self.symbols.resolve(access.base).unwrap_or_default();
                        target
                            .span
                            .ensure(!scope.is_capture(name), "event capture is read-only")?;
                        let lexical = scope.kinds.contains_key(path_head(name))
                            || scope.locals.contains(&path_head(name));
                        let host = !lexical && self.externs.contains_key(name);
                        let intent = op.tag == "write-intent";
                        op.span.ensure(
                            (!host || intent) && (!intent || host || lexical),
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
                    let named = emit_fields(op).count();
                    let arg = op.prop("arg");
                    op.span.ensure(
                        op.children.is_empty()
                            && op.args().count() == 1
                            && op.entries.len() == 1 + usize::from(arg.is_some()) + named
                            && (named == 0 || arg.is_none()),
                        "emit takes an action and optional payload",
                    )?;
                    let action = op.require_arg(0)?;
                    let forwards_event = template_event(action).is_some();
                    if scope.validate
                        && !self.actions.is_empty()
                        && let Some(name) = action.as_str()
                    {
                        action
                            .span
                            .ensure(self.actions.contains(name), "action is not declared")?;
                    }
                    for entry in op.entries.iter() {
                        if forwards_event && std::ptr::eq(entry, action) {
                            continue;
                        }
                        self.compile_entry(entry, scope)?;
                        check_reads(self, entry, writes)?;
                        body.entry(self, source, entry, &scope.locals, None)?;
                    }
                    if let Some(signature) = action
                        .as_str()
                        .and_then(|name| self.action_signatures.get(name))
                    {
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
                            signature.accepts_arity(arg.is_some() || named != 0)
                                && arg.is_none_or(accepts),
                            "action payload does not match its signature",
                        )?;
                    }
                    if !forwards_event {
                        body.action_entry(self, source, action, &scope.locals)?;
                    }
                }
                _ => return Err(invalid(op.span, "invalid event operation").into()),
            }
        }
        scope.locals.truncate(local_count);
        scope.captures.truncate(capture_count);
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
        let mut context_scope;
        let scope = if nodes.iter().any(|node| node.tag == "consume") {
            context_scope = Box::new(scope.clone());
            &mut *context_scope
        } else {
            scope
        };
        let count = scope.locals.len();
        let capture_count = scope.captures.len();
        let scopes = self.enter_compile_block(source, body, scope, nodes, depth)?;
        let lexical = scope.template_depth.is_some();
        for node in nodes {
            if lexical && matches!(node.tag.as_str(), "provide" | "consume")
                || implicit_slot && (node.slot_input() || call_instance_child(node))
            {
                continue;
            }
            self.compile_node(source, node, body, scope, depth)?;
            if node.tag == "let" {
                let name = node.name()?;
                if name != "_" {
                    scope.push_capture(name);
                }
            }
        }
        for _ in 0..scopes {
            body.leave_action_scope();
        }
        scope.locals.truncate(count);
        scope.captures.truncate(capture_count);
        Ok(())
    }

    #[inline(never)]
    fn enter_compile_block<'a>(
        &mut self,
        source: &'a UiBlueprint,
        body: &mut ManifestBody,
        scope: &mut CompileScope<'a>,
        nodes: &'a [Node],
        depth: usize,
    ) -> Checked<usize> {
        let lexical = scope.template_depth.is_some();
        let template_root = scope.template_depth == Some(depth);
        let aliases = scope.locals.len();
        if lexical {
            for node in nodes.iter().filter(|node| node.tag == "consume") {
                if let Some(entry) = node.prop("default") {
                    self.compile_entry(entry, scope)?;
                }
            }
        }
        let consumers = lexical
            && body.enter_consumers(self, source, nodes, &mut scope.locals, template_root)?;
        if consumers {
            for (index, node) in nodes
                .iter()
                .filter(|node| node.tag == "consume")
                .enumerate()
            {
                if let (Some(name), Some(ty)) = (node.text("as"), self.type_tables.get(node.span)) {
                    let (kind, nullable) = ty.storage();
                    scope.kinds.insert(name, kind.unwrap_or(ValueKind::Null));
                    scope.loops.retain(|(item, _)| *item != name);
                    if nullable {
                        scope.nullable.insert(name);
                    } else {
                        scope.nullable.remove(name);
                    }
                    if !node.flag("inout") {
                        scope.captures.push(aliases + index);
                    }
                }
            }
        }
        if lexical {
            for node in nodes.iter().filter(|node| node.tag == "provide") {
                if node.flag("writable") {
                    self.compile_entry(&writable_provider(node)?, scope)?;
                } else {
                    self.compile_entry(node.require_arg(1)?, scope)?;
                }
            }
        }
        let providers = lexical && body.enter_providers(self, source, nodes, &scope.locals)?;
        Ok(usize::from(consumers) + usize::from(providers))
    }

    fn compile_node<'a>(
        &mut self,
        source: &'a UiBlueprint,
        node: &'a Node,
        body: &mut ManifestBody,
        scope: &mut CompileScope<'a>,
        depth: usize,
    ) -> Checked<()> {
        let mut arm_scope;
        let scope = if node.tag == "match-arm" {
            arm_scope = scope.clone();
            self.compile_pattern_scope(node, &mut arm_scope)?;
            &mut arm_scope
        } else {
            scope
        };
        if !self.compile_node_entries(source, node, body, scope, depth)? {
            return Ok(());
        }
        if scope.template_depth.is_some() && node.tag == "use" {
            let callee = self.program_callee(node, scope.validate)?;
            if scope.validate {
                self.compile_template(&callee, node.require_arg(0)?.span, depth + 1)?;
            }
            return self.compile_call_slots(source, node, body, scope, depth, &callee);
        }
        let local_count = scope.locals.len();
        let loop_count = scope.loops.len();
        let slot = self.enter_compile_node(source, node, body, scope)?;
        self.compile_children(source, body, scope, (&node.children, depth + 1), false)?;
        if slot {
            body.leave_action_scope();
        }
        scope.locals.truncate(local_count);
        scope.loops.truncate(loop_count);
        Ok(())
    }

    fn compile_pattern_scope<'a>(&self, arm: &'a Node, scope: &mut CompileScope<'a>) -> Result<()> {
        let pattern = self
            .type_tables
            .pattern(arm.span)
            .ok_or_else(|| invalid(arm.span, "unlinked match arm"))?;
        for name in pattern_binders(arm) {
            let ty = pattern
                .bindings()
                .iter()
                .find_map(|binding| (binding.name == name).then_some(binding.ty));
            scope.capture(name, ty);
        }
        Ok(())
    }

    #[inline(never)]
    fn compile_node_entries<'a>(
        &mut self,
        source: &'a UiBlueprint,
        node: &'a Node,
        body: &mut ManifestBody,
        scope: &CompileScope<'a>,
        depth: usize,
    ) -> Checked<bool> {
        self.check_limit(SandboxLimit::Depth, depth, node.span)?;
        if node.tag == "@choreography" {
            let entry = node.prop("observe").expect("lowered observation");
            self.compile_entry(entry, scope)?;
            body.entry(self, source, entry, &scope.locals, None)?;
            body.choreography_assets(source, node)?;
            return Ok(false);
        }
        if node.tag == "tokens" && scope.template_depth.is_some() {
            for token in &node.children {
                inline_token(source, token)?;
                let entry = token.require_arg(0)?;
                self.compile_entry(entry, scope)?;
                body.entry(self, source, entry, &scope.locals, None)?;
            }
            return Ok(false);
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
                node.args().count() == 1
                    && !node.name()?.is_empty()
                    && node.entries.iter().all(|entry| {
                        entry.name.is_none()
                            || matches!(entry.field(), "@event-binder" | "@pack-event")
                            || entry.field().starts_with("@bind:")
                    }),
                "expected an event name and optional payload bindings",
            )?;
            let mut handler = scope.clone();
            for (field, binder) in event_binders(node) {
                let ty = self.type_tables.get(node.span).and_then(|ty| match field {
                    Some(field) => ty.field(field),
                    None => Some(ty),
                });
                let ty = ty.and_then(|ty| {
                    let (kind, nullable) = ty.storage();
                    Some(ExprType::new(kind?, nullable))
                });
                handler.capture(binder, ty);
            }
            self.compile_operations(
                source,
                body,
                &mut handler,
                &node.children,
                &mut FxHashSet::default(),
            )?;
            return Ok(false);
        }
        let parameter = if scope.template_depth == Some(depth) {
            body.parameter_node(node)
        } else {
            None
        };
        self.anchors |= scope.template_depth.is_some() && node.prop("anchor").is_some();
        for entry in &*node.entries {
            let rich_consumer = node.tag == "rich_text" && entry.field() == "value"
                || matches!(
                    node.tag.as_str(),
                    "let" | "computed" | "param" | "out" | "state" | "use"
                );
            self.compile_entry_for(entry, scope, rich_consumer)?;
        }
        body.node_entries(
            self,
            source,
            node,
            &scope.locals,
            parameter,
            scope.template_depth.is_some(),
        )?;
        Ok(true)
    }

    fn program_callee(&self, node: &Node, validate: bool) -> Checked<SmolStr> {
        let callee = self.template_name(node.span.file_id, node.name()?);
        node.span.ensure(
            !validate || self.templates.contains_key(&callee),
            "unknown or private template",
        )?;
        Ok(callee)
    }

    #[inline(never)]
    fn slot_exports<'a>(
        &self,
        source: &'a UiBlueprint,
        callee: &str,
    ) -> Checked<FxHashMap<&'a str, SmallVec<[&'a str; 4]>>> {
        let mut exports = FxHashMap::<_, SmallVec<_>>::default();
        if let Some(Template::Source(index) | Template::Compiled(index)) =
            self.templates.get(callee)
        {
            let mut pending: SmallVec<[_; 8]> =
                source.declarations[*index].children.iter().collect();
            while let Some(part) = pending.pop() {
                if part.tag == "slot" {
                    exports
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
        Ok(exports)
    }

    #[inline(never)]
    fn compile_call_slots<'a>(
        &mut self,
        source: &'a UiBlueprint,
        node: &'a Node,
        body: &mut ManifestBody,
        scope: &mut CompileScope<'a>,
        depth: usize,
        callee: &str,
    ) -> Checked<()> {
        let call = body.call(self, source, callee, node, &scope.locals)?;
        let slot_exports = self.slot_exports(source, callee)?;
        if scope.validate {
            self.validate_element(node)?;
        }
        validate_flow_keys(&node.children)?;
        let mut implicit = false;
        for child in &node.children {
            if call_instance_child(child) {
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
                self.compile_children(source, body, scope, (&node.children, depth + 1), true)?;
            }
            body.leave_action_scope();
            scope.locals.truncate(local_count);
        }
        Ok(())
    }

    #[inline(never)]
    fn enter_compile_node<'a>(
        &mut self,
        source: &'a UiBlueprint,
        node: &'a Node,
        body: &mut ManifestBody,
        scope: &mut CompileScope<'a>,
    ) -> Checked<bool> {
        if scope.template_depth.is_some() && scope.validate {
            self.validate_element(node)?;
        }
        let slot = node.tag == "slot" && body.slot_actions(self, source, node, &scope.locals)?;
        if slot {
            scope
                .locals
                .extend(slot_arguments(node).filter_map(use_argument));
        }
        if matches!(node.tag.as_str(), "for" | "virtual-for") {
            let item = if node.tag == "for" {
                node.loop_inputs()?.1
            } else {
                node.prop("item")
                    .and_then(Entry::as_str)
                    .ok_or_else(|| invalid(node.span, "missing virtual row name"))?
            };
            if item != "_" {
                scope.loops.push((item, node));
                scope.locals.push(item);
            }
            if let Some(index) = loop_index(node) {
                scope.locals.push(index);
            }
        }
        validate_flow_keys(&node.children)?;
        Ok(slot)
    }

    accessors! {
        pub(super) fn check_limit(&self, kind: SandboxLimit, count: usize, span: Span) -> Checked<()> =
            self.sandbox.as_ref().map_or(Ok(()), |sandbox| sandbox.policy.limits.check(kind, count, span));
        pub(super) fn string_limit(&self) -> Option<usize> = Some(self.sandbox.as_ref()?.policy.limits.max_string_bytes);
        pub(super) fn intern(&self, store: &mut DataStore, namespace: Option<&MountId>, path: &str,
            origin: PathOrigin, span: Span) -> Checked<PathId> = {
            let scoped = namespace.map(|mount| mount.qualify(path));
            let name = scoped.as_deref().unwrap_or(path);
            if let Some(sandbox) = &self.sandbox {
                sandbox.access_in(store, namespace.unwrap_or(&sandbox.namespace), name, origin, false, span)?;
            }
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

    fn link_theme_references(&mut self, source: &UiBlueprint, names: &ModuleNames) -> Result<()> {
        let mut pending: Vec<_> = source.declarations("template").collect();
        while let Some(node) = pending.pop() {
            pending.extend(&node.children);
            let Some(entry) = node.prop("theme") else {
                continue;
            };
            let PropExpr::Literal(value) = &entry.value else {
                return fail(entry.span, "expected a theme name or list of names");
            };
            let references = value
                .as_list()
                .unwrap_or_else(|| std::slice::from_ref(value));
            let keys = references
                .iter()
                .map(|value| {
                    let name = entry.need(value.as_str(), "expected a theme name")?;
                    names
                        .resolve(source, &self.visible, name, entry.span)
                        .cloned()
                })
                .collect::<Result<Arc<[_]>>>()?;
            self.theme_references.insert(entry.span, keys);
        }
        Ok(())
    }

    pub(super) fn linked_themes(&self, node: &Node) -> Option<&Arc<[SmolStr]>> {
        self.theme_references.get(&node.prop("theme")?.span)
    }

    pub(super) fn resolve_entry_theme(&self, name: &str) -> Option<&SmolStr> {
        if let Some(scope) = self.source.module_scope(0) {
            scope
                .resolve(SymbolKind::Theme, name)
                .and_then(|symbol| self.theme_declarations.get(&symbol.span))
        } else {
            self.themes.get_key_value(name).map(|(name, _)| name)
        }
    }

    fn validate_element(&self, node: &Node) -> Checked<()> {
        node.validate_host_slot()?;
        node.text_selectable()?;
        node.text_edit_config()?;
        let custom_tag = self.custom_tag(&node.tag);
        if node.tag.contains("::") && custom_tag.is_none() {
            return Err(invalid(node.span, format!("unknown element `{}`", node.tag)).into());
        }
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
            if node_metadata(entry.field()) || entry.field() == "@focus-unavailable" {
                continue;
            }
            let span = entry.span;
            if !is_flow(&node.tag)
                && let Some(name) = &entry.name
            {
                validate_authored_property(canonical_property(&node.tag, name), span, custom_tag)?;
            }
            match entry.field() {
                "theme" => {}
                field if field.starts_with("bind:") => {
                    entry.need(
                        self.expression(entry).and_then(Expr::path_access),
                        "binding requires a path",
                    )?;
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

fn has_compositing(nodes: &[Node]) -> bool {
    let can_isolate = |name: &str| {
        matches!(
            name,
            "opacity"
                | "isolate-layer"
                | "isolation"
                | "blend-mode"
                | "filter"
                | "color-matrix"
                | "backdrop-blur"
                | "backdrop-saturation"
                | "clip-path"
                | "layer"
                | "@animation"
                | "@exit"
        )
    };
    nodes.iter().any(|node| {
        can_isolate(&node.tag)
            || node.tag == "@transition" && node.arg(0).and_then(Entry::as_str) == Some("opacity")
            || node.entries.iter().any(|entry| {
                let field = entry.field().trim_start_matches("bind:");
                can_isolate(field) || field.starts_with("@transition:opacity")
            })
            || has_compositing(&node.children)
    })
}

#[derive(Clone, Debug, Default)]
pub(super) struct Scope<'a> {
    outer: Option<&'a Self>,
    input_role: Option<&'a str>,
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
    slot_sites: Option<&'a [Node]>,
    row: Option<RowScope<'a>>,
    match_site: Option<&'a MatchSite<'a>>,
    virtual_viewport_site: Option<(Span, bool)>,
    slots: Option<(&'a Self, &'a [Node])>,
    forwarded: &'a [Forwarded<'a>],
    command_context: &'a [Forwarded<'a>],
    bound_parameters: &'a [&'a str],
    parameters: &'a [(&'a str, ParameterSupply)],
    routes: &'a [(&'a str, WriteRoute)],
    component: Option<&'a str>,
    component_handle: Option<&'a str>,
    attachment_sites: &'a [AttachmentSite],
    part_forwards: &'a [super::parts::Forward<'a>],
    component_file: u32,
    component_invocation: usize,
    instance_styles: &'a [InstanceStyle<'a>],
    at_component_root: bool,
    caller_classes: &'a [(&'a Entry, DeclaringScope<'a>)],
    component_event: Option<(&'a Node, &'a Scope<'a>)>,
    pack_handlers: &'a [(&'a Node, &'a Scope<'a>)],
    anchor_wrapper: bool,
    skip_named_slots: bool,
}

#[derive(Debug)]
struct MatchSite<'a> {
    authored: Option<&'a str>,
    retained: Option<SmolStr>,
    outer: Option<&'a Self>,
    continuation: Option<MatchContinuation<'a>>,
}

#[derive(Debug)]
struct MatchContinuation<'a> {
    next: &'a Node,
    group: SmolStr,
    site: Option<SmolStr>,
    axes: Option<SmolStr>,
    discriminants: &'a [(&'a PatternCase, Option<TypeId>)],
}

impl MatchContinuation<'_> {
    fn extended_site(&self, node: &Node) -> Option<(SmolStr, Option<SmolStr>, Option<SmolStr>)> {
        let Some(axes) = &self.axes else {
            return Some((self.group.clone(), self.site.clone(), None));
        };
        let suffix = node.text("@derived-key")?.strip_prefix("match:")?;
        let group_suffix = format_smolstr!("{axes:?}:None");
        let group = self.group.strip_suffix(group_suffix.as_str())?;
        let combined = format_smolstr!("{axes},{suffix}");
        let site = self.site.as_ref().and_then(|site| {
            let prefix = site.strip_suffix(axes.as_str())?;
            Some(format_smolstr!("{prefix}{combined}"))
        });
        Some((
            format_smolstr!("{group}{combined:?}:None"),
            site,
            Some(combined),
        ))
    }
}

type Forwarded<'a> = CallProperty<'a, DeclaringScope<'a>>;
type AttachmentSite = (
    Span,
    Option<super::attachments::Handle>,
    Option<super::attachments::Attachment>,
);

struct PreparedCall<'a> {
    caller: &'a Scope<'a>,
    call: &'a Node,
    name: &'a str,
    values: Vec<(&'a str, Expr)>,
    outputs: SmallVec<[(&'a str, PathId); 2]>,
    forwarded: Vec<Forwarded<'a>>,
    command_context: Vec<Forwarded<'a>>,
    caller_classes: Vec<(&'a Entry, DeclaringScope<'a>)>,
    pack_handlers: Vec<(&'a Node, &'a Scope<'a>)>,
    bound_parameters: Vec<&'a str>,
    parameters: Vec<(&'a str, ParameterSupply)>,
    routes: Vec<(&'a str, WriteRoute)>,
    attachment_sites: SmallVec<[AttachmentSite; 2]>,
    part_forwards: Vec<super::parts::Forward<'a>>,
    instance_styles: Vec<InstanceStyle<'a>>,
    invocation: usize,
    instance: Option<InstanceId>,
}

impl<'a> PreparedCall<'a> {
    fn scope<'b>(&'b self, mut frame: Box<Scope<'b>>) -> Box<Scope<'b>> {
        frame.locals = &self.values;
        frame.outputs = &self.outputs;
        frame.outer = None;
        frame.slots = Some((self.caller, &self.call.children));
        frame.link_scope = self.invocation;
        frame.theme_links = None;
        frame.forwarded = &self.forwarded;
        frame.command_context = &self.command_context;
        frame.caller_classes = &self.caller_classes;
        frame.component_event = Some((self.call, self.caller));
        frame.pack_handlers = &self.pack_handlers;
        frame.bound_parameters = &self.bound_parameters;
        frame.parameters = &self.parameters;
        frame.routes = &self.routes;
        frame.component = Some(self.name);
        frame.component_handle = self.call.text("@handle");
        frame.attachment_sites = &self.attachment_sites;
        frame.part_forwards = &self.part_forwards;
        frame.component_file = self.call.span.file_id;
        frame.component_invocation = self.invocation;
        frame.at_component_root = true;
        frame.instance_styles = &self.instance_styles;
        frame.instance = self.instance;
        frame
    }
}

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
struct WriteRoute {
    path: PathAccess<PathId>,
    policy: Option<CommitPolicy>,
}

impl WriteRoute {
    fn with_channel(mut self, channel: Option<VectorChannel>) -> Self {
        self.path.channel = channel.or(self.path.channel);
        self
    }
}

struct ForwardedValue {
    value: Expr,
    writer: Option<WriteRoute>,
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
    values: &'a [ContextValue],
}

#[derive(Clone, Copy, Debug)]
struct ContextValue {
    id: ContextId,
    path: PathId,
    writer: Option<WriteRoute>,
}

#[derive(Default)]
struct ContextBindings<'a> {
    values: SmallVec<[(&'a str, Expr); 2]>,
    routes: SmallVec<[(&'a str, WriteRoute); 2]>,
}

impl Context<'_> {
    fn lookup(&self, id: ContextId) -> Option<ContextValue> {
        std::iter::successors(Some(self), |scope| scope.outer)
            .find_map(|scope| scope.values.iter().rfind(|value| value.id == id).copied())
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
    #[inline(never)]
    fn boxed_child(&'a self, group: SmolStr) -> Box<Self> {
        Box::new(self.child(group))
    }

    #[inline(never)]
    fn with_bindings(&'a self, bindings: &'a [(&'a str, Expr)]) -> Box<Self> {
        let mut scope = Box::new(self.clone());
        scope.outer = Some(self);
        scope.locals = bindings;
        scope.parameters = &[];
        scope.routes = &[];
        scope
    }

    fn input_route(&self, name: &str) -> (Option<ParameterSupply>, Option<WriteRoute>) {
        let Some(owner) = std::iter::successors(Some(self), |scope| scope.outer).find(|scope| {
            scope.locals.iter().any(|(key, _)| *key == name)
                || scope
                    .row
                    .is_some_and(|row| row.item != "_" && row.item == name)
        }) else {
            return (None, None);
        };
        let supply = owner
            .parameters
            .iter()
            .find_map(|(key, supply)| (*key == name).then_some(*supply));
        let route = owner
            .routes
            .iter()
            .find_map(|(key, route)| (*key == name).then_some(*route));
        (supply, route)
    }

    fn parameter_supply(&self, name: &str) -> Option<ParameterSupply> {
        self.input_route(name).0
    }

    fn passes_binding(&self, program: &CompiledModule, name: &str, entry: &Entry) -> bool {
        self.bound_parameters.contains(&name) && program.is_parameter_reference(entry, name)
    }

    fn inherit_root_properties(&mut self, scope: &Self) {
        self.forwarded = scope.forwarded;
        self.command_context = scope.command_context;
        self.bound_parameters = scope.bound_parameters;
        self.caller_classes = scope.caller_classes;
        self.at_component_root = scope.at_component_root;
    }

    fn retained_site(&self, authored: &SmolStr) -> SmolStr {
        std::iter::successors(self.match_site, |site| site.outer)
            .find_map(|site| {
                let suffix = authored.strip_prefix(site.authored?)?;
                let retained = site.retained.as_deref()?;
                (suffix.is_empty() || suffix.starts_with('/'))
                    .then(|| format_smolstr!("{retained}{suffix}"))
            })
            .unwrap_or_else(|| authored.clone())
    }

    accessors! {
        pub(super) fn for_theme(theme: ThemeScope) -> Self = Self { theme, ..Self::default() };
        fn child(&'a self, group: SmolStr) -> Self = Self {
            outer: Some(self), group, theme: self.theme.clone(), theme_links: self.theme_links,
            input_role: self.input_role,
            slots: self.slots, positional: self.positional,
            link_scope: self.link_scope, instance: self.instance, local_instance: self.local_instance,
            rows: self.rows.clone(), context: self.context,
            match_site: self.match_site,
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
                    .or_else(|| scope.row.filter(|row| row.item != "_").and_then(|row| {
                        Some((Local::Row(row), suffix(row.item)?))
                    }))
            })?;
            Some(value)
        };
        fn project_slot(&self, name: &str) -> Option<SlotContent<'a>> = {
            let mut frame = self;
            let mut relays = SmallVec::new();
            loop {
                let (caller, nodes) = frame.slots?;
                let (children, slot) = projected_slot(nodes, name)?;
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
    pub(super) node_ref_epoch: Option<NodeRefEpoch>,
    conditional_parts: usize,
    slot_outputs: FxHashMap<(SmolStr, SmolStr, Vec<ValueKey>), bool>,
    active_slot_probes: FxHashSet<(SmolStr, SmolStr, Vec<ValueKey>)>,
    measuring_output: Option<bool>,
    pub(super) virtual_adapters: Option<&'a super::virtual_adapter::VirtualAdapters>,
    pub(super) instances: Instances,
    pub(super) previous_instances: Option<&'a Instances>,
    pub(super) staged_instances: Option<&'a Instances>,
    pub(super) root_owner: Option<InstanceId>,
    pub(super) root_theme: ThemeScope,
    pub(super) state_defaults: StateDefaults,
    pub(super) choreography: Vec<super::choreography::Observation>,
}
impl<'program> Expansion<'program> {
    fn instance(
        &mut self,
        scope: &Scope<'_>,
        node: &Node,
        owner: Option<&str>,
    ) -> Option<InstanceId> {
        let previous = self.previous_instances?;
        let sites = self.program.sites.as_ref()?;
        let site = scope.retained_site(sites.key(node)?);
        let singleton_site = sites
            .singleton_call(node)
            .map(|site| scope.retained_site(site));
        let (site, owner) = if let Some(declaration) =
            owner.and_then(|name| name.strip_prefix(SPECIALIZED_TEMPLATE))
        {
            // Keep physical declaration identity in the key and expose the authored name.
            (
                format_smolstr!("template:{declaration:?}:{site}"),
                declaration.rsplit("::").next(),
            )
        } else {
            (site, owner)
        };
        let key = InstanceKey {
            parent: scope.instance?,
            site,
            rows: scope.rows.clone(),
        };
        Some(
            self.instances
                .preserve(previous, self.staged_instances, key, owner, singleton_site),
        )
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
                let key = scope.retained_site(key.expect("compiled lexical theme owner"));
                format_smolstr!("theme:{key}")
            },
        );
        let key = InstanceKey {
            parent: scope.instance.expect("lexical theme has an instance"),
            site,
            rows: scope.rows.clone(),
        };
        self.instances.preserve(
            self.previous_instances.expect("previous instances"),
            self.staged_instances,
            key,
            None,
            None,
        )
    }

    fn instance_locals<'a>(
        &mut self,
        frame: &Scope<'a>,
        nodes: &'a [Node],
        locals: &mut InstanceLocals<'a>,
    ) -> Checked<()> {
        let Some(instance) = frame.instance else {
            return Ok(());
        };
        for node in nodes
            .iter()
            .filter(|node| matches!(node.tag.as_str(), "state" | "computed" | "out"))
        {
            let name = node.name()?;
            let entry = node.require_arg(1)?;
            let authored = authored_kind(node);
            let linked = self.program.type_tables.get(node.span);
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
                self.store.set_local_type(path, linked);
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
                .and_then(|previous| previous.get(instance, name))
                .or_else(|| self.staged_instances?.get(instance, name));
            // A hard reset has already cleared the values under these same declarations.
            let resetting = self.state_defaults == StateDefaults::Reset;
            let previous = previous.filter(|(old, path)| {
                if !self.store.is_local_state(*path) {
                    return false;
                }
                let previous_type = self.store.local_type(*path);
                if previous_type != linked.as_ref()
                    && [previous_type, linked.as_ref()]
                        .into_iter()
                        .flatten()
                        .any(|ty| ty.contains_nominal())
                {
                    return false;
                }
                if let Some(kind) = authored.filter(|_| !resetting) {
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
            self.store.set_local_type(path, linked);
            self.instances.insert(instance, name.into(), kind, path);
            locals.values.push((name, Expr::Direct(path)));
        }
        Ok(())
    }

    fn initialize_instance(
        &mut self,
        scope: &Scope<'_>,
        locals: &InstanceLocals<'_>,
    ) -> Checked<()> {
        let mut computed = SmallVec::<[_; 2]>::new();
        let mut dependents = FxHashMap::<_, SmallVec<[_; 2]>>::default();
        for &(entry, path) in &locals.computed {
            let expr = self.bind(scope, entry)?;
            if !locals.defaults.is_empty() {
                for dependency in expr.dependencies() {
                    dependents.entry(dependency).or_default().push(path);
                }
            }
            computed.push((path, entry.span, Some(expr)));
        }
        // Visiting defaults in reverse gives each computed its last state dependency.
        let mut waits_for_state = FxHashMap::default();
        for (index, &(_, path)) in locals.defaults.iter().enumerate().rev() {
            let mut work =
                SmallVec::<[_; 4]>::from_iter(dependents.get(&path).into_iter().flatten().copied());
            while let Some(path) = work.pop() {
                if let std::collections::hash_map::Entry::Vacant(site) = waits_for_state.entry(path)
                {
                    site.insert(index);
                    work.extend(dependents.get(&path).into_iter().flatten().copied());
                }
            }
        }
        for (index, &(entry, path)) in locals.defaults.iter().enumerate() {
            let expr = self.bind(scope, entry)?;
            if self.state_defaults != StateDefaults::Reset
                && !self.store.needs_state_default(path, &expr)
            {
                continue;
            }
            if expr.dependencies().next().is_some() {
                // Install ready paths for indirect readers such as theme tokens,
                // plus the paths this default reads from the remaining declarations.
                let ready = computed.iter().filter_map(|(path, _, expr)| {
                    (expr.is_some() && waits_for_state.get(path).is_none_or(|&last| last < index))
                        .then_some(*path)
                });
                let mut reads = SmallVec::<[_; 4]>::from_iter(expr.dependencies().chain(ready));
                while let Some(read) = reads.pop() {
                    if let Some((_, span, pending)) =
                        computed.iter_mut().find(|(path, ..)| *path == read)
                        && let Some(derived) = pending.take()
                    {
                        reads.extend(derived.dependencies());
                        self.queue_scoped_computed(read, derived, *span)?;
                    }
                }
                self.store.settle(None)?;
            }
            let value = self.evaluate(&expr, entry.span)?;
            self.publish_state_default(path, expr, value, entry.span)?;
        }
        for (path, span, expr) in computed {
            if let Some(expr) = expr {
                self.queue_scoped_computed(path, expr, span)?;
            }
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
        &mut self,
        scope: &Scope<'_>,
        nodes: &'a [Node],
    ) -> Checked<ContextBindings<'a>> {
        let mut bindings = ContextBindings::default();
        for node in nodes.iter().filter(|node| node.tag == "consume") {
            let name = node.name()?;
            let alias = node.text("as").unwrap_or(name);
            let id = need(context_id(node), node.span, "missing linked context ID")?;
            let value = if let Some(provider) = scope.context.and_then(|context| context.lookup(id))
            {
                if node.flag("inout-required") {
                    node.span.ensure(
                        provider.writer.is_some(),
                        "required context provider is read-only",
                    )?;
                    self.check_write(provider.path, node.span)?;
                }
                let value = Expr::Direct(provider.path);
                if node.flag("inout")
                    && let Some(writer) = provider.writer
                {
                    bindings.routes.push((alias, writer));
                    value
                } else {
                    value.read_only()
                }
            } else if let Some(fallback) = node.prop("default") {
                self.bind(scope, fallback)?.read_only()
            } else if !node.flag("inout-required")
                && let Some(value) = self.program.type_tables.context_default(id)
            {
                Expr::literal(value.clone())
            } else {
                return Err(invalid(node.span, format!("no lexical provider for `{name}`")).into());
            };
            bindings.values.push((alias, value));
        }
        Ok(bindings)
    }

    fn providers(
        &mut self,
        scope: &Scope<'_>,
        nodes: &[Node],
    ) -> Checked<SmallVec<[ContextValue; 2]>> {
        let mut values = SmallVec::new();
        for node in nodes.iter().filter(|node| node.tag == "provide") {
            let name = node.name()?;
            let id = need(context_id(node), node.span, "missing linked context ID")?;
            let entry = node.require_arg(1)?;
            let (path, writer) = if node.flag("writable") {
                let target = writable_provider(node)?;
                let value = self.bind(scope, &target)?;
                let writer = target.need(
                    self.write_route(scope, &target, &value),
                    "writable provider requires a mutable path and rejects read-only inputs",
                )?;
                self.check_write(writer.path.base, target.span)?;
                let path = match writer.path.channel {
                    Some(channel) => target.need(
                        self.store.project_channel(writer.path.base, channel),
                        "unavailable vector binding",
                    )?,
                    None => writer.path.base,
                };
                (path, Some(writer))
            } else {
                let expr = self.bind(scope, entry)?;
                let instance = self
                    .instance(scope, node, None)
                    .expect("compiled provider has an instance");
                let path = self.scoped_local(instance, "context", name, node.span)?;
                self.queue_scoped_computed(path, expr, entry.span)?;
                (path, None)
            };
            values.push(ContextValue { id, path, writer });
        }
        Ok(values)
    }

    fn check_write(&self, path: PathId, span: Span) -> Checked<()> {
        let source = self.store.row_source_path(path);
        if let Some(sandbox) = &self.program.sandbox
            && let Some(origin) = self.store.origin(source)
        {
            let name = self.store.resolve_path(source).unwrap_or_default();
            sandbox.access_in(self.store, self.namespace, name, origin, true, span)?;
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
        pool: Option<&mut super::row_pool::InitialRowSeed<'_>>,
    ) -> Checked<Vec<Desired>>
    where
        'program: 'a,
    {
        let mut out = Vec::new();
        root.component = Some(
            self.program
                .entry_template_name(template)
                .unwrap_or(template),
        );
        root.input_role = self.program.template_input_role(template);
        root.at_component_root = true;
        self.template_body(&root, nodes, &mut out, 1, None, pool)?;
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
        pool: Option<&mut super::row_pool::InitialRowSeed<'_>>,
    ) -> Checked<()> {
        let output_names = self.block_outputs(frame, nodes)?;
        let mut locals = InstanceLocals::default();
        self.instance_locals(frame, nodes, &mut locals)?;
        let local_instance = frame.instance.filter(|_| !locals.values.is_empty());
        locals.values.extend(
            output_names
                .iter()
                .map(|(name, path)| (name.as_str(), Expr::Direct(*path))),
        );
        let mut lexical = frame.boxed_child(frame.group.clone());
        lexical.local_instance = local_instance;
        lexical.locals = &locals.values;
        let consumers = self.consumers(&lexical, nodes)?;
        let mut body = lexical.boxed_child(frame.group.clone());
        body.locals = &consumers.values;
        body.routes = &consumers.routes;
        body.slot_sites = Some(nodes);
        body.inherit_root_properties(frame);
        body.theme = self.theme_scope(&body, None, nodes)?;
        if depth == 1 {
            self.root_theme = body.theme.clone();
        }
        self.initialize_instance(&body, &locals)?;
        if let Some(pool) = pool {
            pool.stage(
                self.store,
                &self.instances,
                body.local_instance,
                self.namespace,
            )?;
            self.store.settle(None)?;
        }
        let values = self.providers(&body, nodes)?;
        let context = Context {
            outer: body.context,
            values: &values,
        };
        if !values.is_empty() {
            body.context = Some(&context);
        }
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
            let routed;
            let name = if let Some(role) = scope.input_role
                && let Some(field) = name
                    .strip_prefix("$input.")
                    .filter(|field| !field.contains('.'))
            {
                routed = format_smolstr!("$input.{role}.{field}");
                routed.as_str()
            } else {
                name
            };
            if let Some(reference) = name
                .strip_prefix('&')
                .filter(|reference| !reference.contains('.'))
            {
                return Expr::lexical_node_ref(scope.link_scope, reference);
            }
            if let Some(slot) = name.strip_prefix("@slot:") {
                return Expr::literal(Bool(scope.project_slot(slot).is_some()));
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
            if origin == PathOrigin::Host
                && let Some(value) = self.store.admitted_extern(&path)
            {
                if let Some(sandbox) = sandbox
                    && let Err(issue) = sandbox.access_in(
                        self.store,
                        self.namespace,
                        &path,
                        origin,
                        false,
                        entry.span,
                    )
                {
                    error.get_or_insert(issue);
                }
                return value;
            }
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
        let mut selected = None;
        let mut writer = None;
        let mut local_alternate = false;
        if let Some(expression) = self.program.expression(entry) {
            for (index, (head, suffix)) in expression.coalesce_spine().enumerate() {
                let terminal_alternate = index != 0 && suffix.is_none();
                let access = head
                    .source_path()
                    .map(PathAccess::whole)
                    .or_else(|| terminal_alternate.then(|| head.path_access()).flatten());
                let parameter = access.and_then(|access| {
                    let name = self.program.symbols.resolve(access.base)?;
                    let (supply, route) = scope.input_route(name);
                    let supply =
                        supply.or_else(|| route.map(|_| ParameterSupply::ForwardedBinding))?;
                    Some((
                        name,
                        supply,
                        route.map(|route| route.with_channel(access.channel)),
                    ))
                });
                if let Some((name, supply, route)) = parameter {
                    if supply == ParameterSupply::Omitted {
                        if suffix.is_some() {
                            continue;
                        }
                        if !materialize {
                            return Ok(ForwardedValue {
                                value: Expr::literal(Null),
                                writer: None,
                                present: false,
                            });
                        }
                    }
                    writer = route;
                    let known_supplied = matches!(scope.lookup(name),
                        Some((Local::Expr(value), "")) if value.constant().is_some_and(|value| value != &Null));
                    let known_route = route.is_some_and(|route| {
                        self.store
                            .resolve_path(route.path.base)
                            .and_then(|path| self.program.externs.get(path))
                            .is_some_and(|(contract, _)| !contract.nullable)
                    });
                    selected = if known_supplied || known_route {
                        Some(head)
                    } else {
                        suffix.or(Some(head))
                    };
                } else {
                    local_alternate = terminal_alternate && access.is_some();
                    selected = suffix.or(Some(head));
                }
                break;
            }
        }
        let value = self.bind_compiled(scope, entry, selected.as_ref())?;
        if local_alternate {
            writer = value
                .path_access()
                .filter(|path| {
                    self.store.is_local_state(path.base) && self.store.is_writable(path.base)
                })
                .map(|path| WriteRoute { path, policy: None });
        }
        if let Some(writer) = &mut writer {
            writer.policy = inherited_policy(entry.span, explicit, writer.policy)?;
        }
        Ok(ForwardedValue {
            value,
            writer,
            present: true,
        })
    }

    fn input_route_for(
        &self,
        scope: &Scope<'_>,
        entry: &Entry,
    ) -> (Option<ParameterSupply>, Option<WriteRoute>) {
        let Some(access) = self.program.expression(entry).and_then(Expr::path_access) else {
            return (None, None);
        };
        let name = self
            .program
            .symbols
            .resolve(access.base)
            .expect("compiled symbol");
        let (supply, route) = scope.input_route(name);
        (
            supply,
            route.map(|route| route.with_channel(access.channel)),
        )
    }

    fn write_route(&self, scope: &Scope<'_>, entry: &Entry, value: &Expr) -> Option<WriteRoute> {
        let (supply, route) = self.input_route_for(scope, entry);
        if supply.is_some() || route.is_some() {
            return route;
        }
        Some(WriteRoute {
            path: value.path_access()?,
            policy: None,
        })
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
                    if self.store.substitutes_missing_extern(name) { continue; }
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
            entry.span.ensure(expr.dependencies().all(|path| !self.store.is_diagnostic_redacted(path)),
                "secret expression cannot control public topology or effects")?;
            if let Some(Bool(value)) = expr.constant() {
                return Ok(Bool(*value));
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
            locals: &consumers.values,
            routes: &consumers.routes,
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
        if scope.instance.is_none() {
            return Ok(outputs);
        }
        for (node, conditional) in crate::lowering::types::block_handles(nodes) {
            let handle = node.text("@handle").expect("handle was collected");
            if node.tag != "use" {
                self.output_paths(scope, node, handle, conditional, &mut outputs)?;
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
            if node.tag == "let" {
                self.bind_let(scope, node, &mut bindings)?;
                continue;
            }
            if self.measuring_output == Some(true) {
                break;
            }
            let lexical = (!bindings.is_empty()).then(|| scope.with_bindings(&bindings));
            let scope = lexical.as_deref().unwrap_or(scope);
            if node.tag == "@choreography" && self.measuring_output.is_none() {
                self.observe_choreography(scope, node)?;
            }
            if !projected_content(node) || scope.skip_named_slots && node.slot_input() {
                continue;
            }
            let seated = node.text("@input-seat").map(|role| {
                Box::new(Scope {
                    input_role: Some(role),
                    ..scope.clone()
                })
            });
            let scope = seated.as_deref().unwrap_or(scope);
            if !self.select_branch(scope, node, depth, &mut branch)? {
                continue;
            }
            let tag = node.tag.as_str();
            let ordinal = ordinals.entry(tag).or_default();
            let (identity, explicit_key) =
                self.child_identity(scope, nodes, node, row_key, *ordinal)?;
            *ordinal += 1;
            if !is_flow(tag) {
                if let Some(output) = &mut self.measuring_output {
                    *output = true;
                    continue;
                }
                let child = self.element_scope(scope, node)?;
                self.element(&child, scope, node, identity, depth, out)?;
                if let Some(key) = explicit_key {
                    out.last_mut().expect("expanded element").public_key = Some(key);
                }
                continue;
            }
            let mut child = self.flow_scope(scope, node, &identity, row_key)?;
            let children = node.children.as_slice();
            match tag {
                "match" => self.visit_match(scope, child, node, |expansion, child, arm| {
                    expansion.expand(child, &arm.children, out, depth + 1)
                }),
                "if" | "else-if" | "else" => self.expand(&child, children, out, depth + 1),
                "for" => {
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
                    )
                }
                "use" => self.expand_use(scope, child, node, out, depth + 1, None),
                "virtual-for" => self.virtual_rows(&child, node, out, depth + 1),
                _ => self.expand_slot(scope, child, node, identity, out, depth),
            }?;
        }
        Ok(())
    }

    #[inline(never)]
    fn bind_let<'a>(
        &mut self,
        scope: &Scope<'_>,
        node: &'a Node,
        bindings: &mut Vec<(&'a str, Expr)>,
    ) -> Checked<()> {
        let value = {
            let lexical = (!bindings.is_empty()).then(|| scope.with_bindings(bindings));
            let scope = lexical.as_deref().unwrap_or(scope);
            self.bind(scope, node.require_arg(1)?)?.read_only()
        };
        let name = node.name()?;
        if name != "_" {
            bindings.push((name, value));
        }
        Ok(())
    }

    #[inline(never)]
    fn observe_choreography(&mut self, scope: &Scope<'_>, node: &Node) -> Checked<()> {
        let entry = node.prop("observe").expect("lowered observation");
        let value = self.read(scope, entry)?;
        self.choreography.push(super::choreography::Observation {
            instance: scope.instance.expect("compiled choreography instance"),
            declaration: node.span,
            value,
        });
        Ok(())
    }

    #[inline(never)]
    fn element_scope<'a>(
        &mut self,
        scope: &'a Scope<'a>,
        node: &'a Node,
    ) -> Checked<Box<Scope<'a>>> {
        let mut child = scope.boxed_child(SmolStr::default());
        child.input_role = node.text("@input-seat").or(child.input_role);
        if scope.theme_links.is_some()
            && let Some(anchor) = self.opener_reference(&child, scope, node)?
        {
            child.theme = self.opener_theme(scope, node, &anchor)?;
        }
        child.forwarded = scope.forwarded;
        child.theme = self.theme_scope(&child, Some(node), &node.children)?;
        Ok(child)
    }

    #[inline(never)]
    fn flow_scope<'a>(
        &mut self,
        scope: &'a Scope<'a>,
        node: &Node,
        identity: &Identity,
        row_key: Option<&'a ValueKey>,
    ) -> Checked<Box<Scope<'a>>> {
        let group = if node.tag == "slot" {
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
        let mut child = scope.boxed_child(group);
        child.row_key = row_key;
        child.positional |= identity.ordinal.is_some();
        match node.tag.as_str() {
            "if" | "else-if" | "else" => {
                child.theme = self.theme_scope(&child, Some(node), &node.children)?;
                child.inherit_root_properties(scope);
            }
            "match" | "for" | "virtual-for" => child.inherit_root_properties(scope),
            "use" => child.theme = self.theme_scope(&child, Some(node), &node.children)?,
            _ => {}
        }
        Ok(child)
    }

    #[inline(never)]
    fn visit_match(
        &mut self,
        scope: &Scope<'_>,
        child: Box<Scope<'_>>,
        node: &Node,
        visit: impl FnOnce(&mut Self, &Scope<'_>, &Node) -> Checked<()>,
    ) -> Checked<()> {
        let snapshot = match_tests(node)
            .map(|entry| self.read(scope, entry))
            .collect::<Checked<SmallVec<[UiValue; 8]>>>()?;
        let selected = match_arms(node).find_map(|arm| {
            let pattern = self.program.type_tables.pattern(arm.span)?;
            Some((arm, pattern, pattern.select_product(&snapshot)?))
        });
        let (arm, pattern, selection) =
            selected.ok_or_else(|| invalid(node.span, "match did not select an arm"))?;
        let bindings: HandlerLocals<'_> = pattern
            .bindings()
            .iter()
            .zip(selection.values)
            .map(|(binding, value)| (binding.name.as_str(), Expr::literal(value.clone())))
            .collect();
        let mut child = child;
        child.theme = self.theme_scope(&child, Some(node), &node.children)?;
        let sites = self
            .program
            .sites
            .as_ref()
            .and_then(|sites| Some((sites.key(node)?, sites.key(arm)?)));
        let continued = scope
            .match_site
            .and_then(|site| site.continuation.as_ref())
            .filter(|branch| std::ptr::eq(branch.next, node))
            .and_then(|branch| branch.extended_site(node).map(|site| (branch, site)));
        let mut discriminants = SmallVec::<[(&PatternCase, Option<TypeId>); 8]>::new();
        let (group, site, axes) = if let Some((branch, site)) = continued {
            discriminants.extend_from_slice(branch.discriminants);
            site
        } else {
            (
                child.group.clone(),
                sites.map(|(node, _)| scope.retained_site(node)),
                node.text("@derived-key").map(SmolStr::new),
            )
        };
        let graph = &self.program.type_tables;
        let columns = graph
            .match_columns(node.span)
            .iter()
            .copied()
            .chain(std::iter::repeat(None));
        discriminants.extend(selection.alternative.columns().iter().zip(columns));
        let arm_key = arm.text("@site-key");
        let case = super::MountedBlueprint::match_branch_key(arm_key, &discriminants, graph);
        child.group = format_smolstr!("{group}/{case}");
        let retained = site.as_ref().map(|site| format_smolstr!("{site}/{case}"));
        // A chain of matches with a single projected child has the same identity as its product.
        let continuation = nested_match(arm)
            .filter(|next| {
                discriminants.len() + match_tests(next).count() <= 8
                    && self
                        .program
                        .sites
                        .as_ref()
                        .is_none_or(|sites| sites.can_flatten_match(next))
            })
            .map(|next| MatchContinuation {
                next,
                group,
                site,
                axes,
                discriminants: &discriminants,
            });
        let match_site = MatchSite {
            authored: sites.map(|(_, arm)| arm.as_str()),
            retained,
            outer: scope.match_site,
            continuation,
        };
        child.match_site = Some(&match_site);
        child.locals = &bindings;
        child.theme = self.theme_scope(&child, Some(arm), &arm.children)?;
        visit(self, &child, arm)
    }

    #[inline(never)]
    fn child_identity(
        &mut self,
        scope: &Scope<'_>,
        nodes: &[Node],
        node: &Node,
        row_key: Option<&ValueKey>,
        ordinal: usize,
    ) -> Checked<(Identity, Option<SmolStr>)> {
        let tag = node.tag.as_str();
        let flow = is_flow(tag);
        let mut key_kind = super::IdentityKeyKind::Derived;
        let explicit_key = if !flow {
            if let Some(entry) = node.prop("key") {
                let value = self.read(scope, entry)?;
                Some(match value {
                    UiValue::Str(key) if !key.is_empty() => {
                        key_kind = super::IdentityKeyKind::Text;
                        key.as_ref().into()
                    }
                    UiValue::I64(key) => {
                        key_kind = super::IdentityKeyKind::Signed;
                        format_smolstr!("{key}")
                    }
                    UiValue::U64(key) => {
                        key_kind = super::IdentityKeyKind::Unsigned;
                        format_smolstr!("{key}")
                    }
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

        let identity = Identity {
            group: scope.group.clone(),
            ordinal: key.is_none().then_some(ordinal),
            key: key.unwrap_or_else(|| tag.into()),
            key_kind,
        };

        Ok((identity, explicit_key))
    }

    #[inline(never)]
    fn select_branch(
        &mut self,
        scope: &Scope<'_>,
        node: &Node,
        depth: usize,
        branch: &mut Option<bool>,
    ) -> Checked<bool> {
        self.visit(node.span)?;
        self.program
            .check_limit(SandboxLimit::Depth, depth, node.span)?;
        let tag = node.tag.as_str();
        if matches!(tag, "if" | "else-if" | "else" | "for" | "match") || node.prop("when").is_some()
        {
            self.conditional_parts += 1;
        }
        let continued = match tag {
            "if" => false,
            "else-if" | "else" => (*branch).ok_or_else(|| {
                invalid(node.span, "branch requires a preceding `if` or `else-if`")
            })?,
            _ => {
                *branch = None;
                false
            }
        };
        if matches!(tag, "if" | "else-if") {
            let matched = !continued && self.condition(scope, node.require_arg(0)?)?;
            *branch = Some(continued || matched);
            if !matched {
                return Ok(false);
            }
        } else if tag == "else" {
            *branch = None;
            if continued {
                return Ok(false);
            }
        }
        if let Some(guard) = node.prop("when")
            && !self.condition(scope, guard)?
        {
            return Ok(false);
        }
        Ok(true)
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn expand_slot(
        &mut self,
        scope: &Scope<'_>,
        child: Box<Scope<'_>>,
        node: &Node,
        identity: Identity,
        out: &mut Vec<Desired>,
        depth: usize,
    ) -> Checked<()> {
        let SlotContent {
            caller,
            children,
            slot,
            relays,
        } = scope.project_slot(node.name()?).unwrap_or(SlotContent {
            caller: scope,
            children: &node.children,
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
        let mut child = child;
        child.group = group;
        child.outer = Some(caller);
        child.input_role = caller.input_role;
        child.theme = caller.theme.clone();
        child.theme_links = None;
        child.instance = slot_instance;
        child.local_instance = caller.local_instance;
        child.slots = caller.slots;
        child.component = caller.component;
        child.part_forwards = caller.part_forwards;
        child.component_file = caller.component_file;
        child.component_invocation = caller.component_invocation;
        child.component_event = caller.component_event;
        if values.is_empty() {
            child.link_scope = caller.link_scope;
        }
        child.skip_named_slots = slot.is_none();
        child.locals = &values;
        // A call's tokens were installed on the call instance before implicit projection.
        let theme_body = if slot.is_none() { &[] } else { children };
        child.theme = self.theme_scope(&child, slot, theme_body)?;
        child.inherit_root_properties(scope);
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
            self.element(&child, &empty_component, &wrapper, identity, depth, out)?;
            let retained = out.last_mut().expect("expanded slot wrapper");
            self.expand(&child, children, &mut retained.children, depth + 1)?;
            return Ok(());
        }
        self.expand(&child, children, out, depth + 1)?;
        Ok(())
    }
    pub(super) fn condition(&mut self, scope: &Scope<'_>, entry: &Entry) -> Checked<bool> {
        let links = scope.theme_links;
        if let Some(value) = links.and_then(|links| links.condition(entry, &scope.theme)) {
            return Ok(value);
        }
        let value = match self.read(scope, entry)? {
            Bool(value) => value,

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
        invocation: usize,
    ) -> Checked<Expr> {
        let scope = Box::new(Scope {
            locals: values,
            parameters,
            theme: theme.clone(),
            link_scope: invocation,
            ..Scope::default()
        });
        let entry = param.arg(1).or_else(|| param.prop("default"));
        let value =
            entry.map_or_else(|| Ok(Expr::literal(Null)), |entry| self.bind(&scope, entry))?;
        Ok(parameter_value(Some(param), value))
    }

    #[inline(never)]
    fn expand_use<'a>(
        &mut self,
        caller: &'a Scope<'a>,
        mut frame: Box<Scope<'a>>,
        call: &'a Node,
        out: &mut Vec<Desired>,
        depth: usize,
        probe: Option<&str>,
    ) -> Checked<()>
    where
        'program: 'a,
    {
        let name = self.program.template_name(call.span.file_id, call.name()?);
        let template = self.program.template(&name, call.span)?;
        frame.input_role = call
            .text("@input-seat")
            .or_else(|| self.program.template_input_role(&name))
            .or(frame.input_role);
        let prepared = self.prepare_call(caller, call, &frame.theme, &name, template)?;
        if let Some(instance) = prepared.instance
            && name.starts_with(SPECIALIZED_TEMPLATE)
            && call.key().is_none()
        {
            frame.group = format_smolstr!("{}/call:{instance:?}", caller.group);
        }
        let scope = prepared.scope(frame);
        self.template_body(&scope, template, out, depth, probe, None)
    }

    // Keep argument evaluation and forwarding temporaries off the recursive expansion stack.
    #[inline(never)]
    fn prepare_call<'a>(
        &mut self,
        caller: &'a Scope<'a>,
        call: &'a Node,
        theme: &ThemeScope,
        name: &'a str,
        template: &'a [Node],
    ) -> Checked<PreparedCall<'a>>
    where
        'program: 'a,
    {
        let owner = self.previous_instances.and_then(|_| {
            if name.starts_with(SPECIALIZED_TEMPLATE) {
                return Some(std::borrow::Cow::Borrowed(template_origin(name)));
            }
            let index = self.program.templates.get(name)?.index()?;
            self.program
                .source
                .template_owner(&self.program.source.declarations[index])
        });
        let params = || template.iter().filter(|node| node.tag == "param");
        let explicit = params().next().is_some();
        let rest = self
            .program
            .templates
            .get(name)
            .and_then(Template::index)
            .is_some_and(|index| {
                self.program.source.declarations[index]
                    .prop("@props-pack")
                    .is_some()
            });
        let mut arguments = Vec::<Forwarded<'_>>::new();
        let mut forwarded = Vec::<Forwarded<'_>>::new();
        let mut caller_classes = Vec::new();
        let authored = DeclaringScope {
            scope: caller,
            inherited_binding: false,
        };
        let pass_rest = forwards_rest(call);
        let mut command_context = Vec::new();
        {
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
                    .filter(|entry| pack(entry))
                    .map(|entry| (entry.field(), entry, authored)),
            );
            if pass_rest {
                forwarded.extend(
                    caller
                        .forwarded
                        .iter()
                        .copied()
                        .filter(|(_, entry, _)| !call_root_property(entry)),
                );
            }
        }
        let properties = call_properties(call, authored, &[], None);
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
        if forwarded
            .iter()
            .any(|(_, entry, _)| !call_root_property(entry))
        {
            call.span.ensure(rest, "template has no Props receiver")?;
        }
        forwarded.extend(call_root_properties(call, authored));
        if caller.at_component_root {
            forwarded.extend(
                caller
                    .forwarded
                    .iter()
                    .copied()
                    .filter(|(_, entry, _)| call_root_property(entry)),
            );
        }
        caller_classes.extend_from_slice(caller.caller_classes);
        let mut values = Vec::new();
        let mut bound_parameters = Vec::new();
        let mut parameters = Vec::new();
        let mut routes = Vec::new();
        for (name, entry, declaring_scope) in arguments {
            let param = params().find(|param| param.name().ok() == Some(name));
            let (value, route) = if forward_mode(entry).is_some() {
                let selected = self.forward_value(declaring_scope.scope, entry)?;
                if !selected.present {
                    continue;
                }
                (selected.value, selected.writer)
            } else {
                let value = self.bind(declaring_scope.scope, entry)?;
                let binding =
                    entry.field().starts_with("bind:") || declaring_scope.inherited_binding;
                let route = if binding {
                    let mut route = entry.need(
                        self.write_route(declaring_scope.scope, entry, &value),
                        "parameter requires a writable route",
                    )?;
                    let explicit = entry.annotation.as_deref().and_then(commit_policy);
                    route.policy = inherited_policy(entry.span, explicit, route.policy)?;
                    Some(route)
                } else {
                    None
                };
                (value, route)
            };
            let binding = route.is_some();
            if let Some(param) = param {
                entry.span.ensure(
                    !binding || param.flag("inout"),
                    "parameter does not accept a writable route",
                )?;
            }
            if let Some(route) = route {
                self.check_write(route.path.base, entry.span)?;
                routes.push((name, route));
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
        let invocation = self.new_link_scope();
        for param in params() {
            let name = param.name()?;
            if param.flag("inout-required") && !bound_parameters.contains(&name) {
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
            let value = self.bind_default_param(&values, &parameters, theme, param, invocation)?;
            values.push((name, value));
            parameters.push((name, ParameterSupply::Omitted));
        }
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
                    component: name,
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
        for &site in self.program.attachments.owner_sites(call.span) {
            sites.push((
                site,
                attachment_handle(caller, call),
                attachment_from(caller, call),
            ));
        }
        Ok(PreparedCall {
            caller,
            call,
            name,
            values,
            outputs,
            forwarded,
            command_context,
            caller_classes,
            pack_handlers,
            bound_parameters,
            parameters,
            routes,
            attachment_sites: sites,
            part_forwards,
            instance_styles,
            invocation,
            instance: call_instance,
        })
    }
    fn rows(
        &mut self,
        scope: &Scope<'_>,
        node: &Node,
        out: &mut Vec<Desired>,
        depth: usize,
        stable: bool,
    ) -> Checked<()> {
        let mut rows_seen = 0;
        let mut archetype = None;
        self.visit_rows(scope, node, stable, |expansion, row| {
            rows_seen += 1;
            if rows_seen == 2 && row.theme == scope.theme {
                archetype = expansion.bake_row_archetype(row, &node.children)?;
            }
            if let Some(rom) = &archetype
                && row.theme == scope.theme
            {
                return expansion.expand_row_archetype(row, &node.children, rom, &mut 0, out);
            }
            expansion.expand(row, &node.children, out, depth)
        })
    }

    fn bake_row_archetype(
        &mut self,
        scope: &Scope<'_>,
        nodes: &[Node],
    ) -> Checked<Option<RowArchetype<'program>>> {
        let program = self.program;
        if program.sandbox.is_some()
            || program.anchors
            || program.style_anchors
            || !program.choreography.is_empty()
            || program.custom_tag("box").is_some()
            || program.custom_tag("text").is_some()
            || !scope.attachment_sites.is_empty()
            || !scope.instance_styles.is_empty()
            || !scope.forwarded.is_empty()
            || !scope.caller_classes.is_empty()
            || !scope.command_context.is_empty()
            || !scope.pack_handlers.is_empty()
            || scope.component_event.is_some()
            || self.measuring_output.is_some()
            || !row_archetype_nodes(nodes, &mut 32)
            || !program
                .rules(
                    self.themes
                        .iter()
                        .map(SmolStr::as_str)
                        .chain(scope.theme.names()),
                )
                .all(|rule| {
                    rule.tokens.is_empty()
                        && rule.properties.iter().all(|(decl, effect)| {
                            effect.is_none()
                                && row_archetype_property(&decl.tag)
                                && decl
                                    .arg(0)
                                    .is_some_and(|entry| matches!(entry.value, Literal(_)))
                        })
                })
        {
            return Ok(None);
        }
        let mut rom = RowArchetype::default();
        self.bake_row_columns(scope, nodes, &mut rom)?;
        Ok(Some(rom))
    }

    fn bake_row_columns(
        &mut self,
        scope: &Scope<'_>,
        nodes: &[Node],
        rom: &mut RowArchetype<'program>,
    ) -> Checked<()> {
        let mut ordinals = FxHashMap::<&str, usize>::default();
        for node in nodes {
            let ordinal = ordinals.entry(&node.tag).or_default();
            let (identity, _) = self.child_identity(scope, nodes, node, None, *ordinal)?;
            let child = self.element_scope(scope, node)?;
            let prepared = self
                .prepare_element(&child, scope, node, identity)?
                .desired
                .node;
            let start = rom.properties.len();
            rom.properties.extend(prepared.props);
            let properties = start..rom.properties.len();
            let start = rom.cascades.len();
            for (_, rule, selector) in self.program.matching_style_rules(
                &node.tag,
                node.span.file_id,
                &prepared.style,
                self.themes,
            ) {
                let rule_start = rom.properties.len();
                for (decl, _) in &rule.properties {
                    let (property, runtime) =
                        super::style::rule_property(&node.tag, None, &decl.tag);
                    let value = self.property(
                        &child,
                        property,
                        decl.require_arg(0)?,
                        (&node.tag, None),
                        decl.text("fallback"),
                        (false, None),
                    )?;
                    rom.properties
                        .push(Property(runtime.into(), value, Some(decl.span)));
                }
                rom.cascades.push(RowCascade {
                    rule,
                    selector,
                    properties: rule_start..rom.properties.len(),
                });
            }
            rom.nodes.push(RowArchetypeNode {
                ordinal: *ordinal,
                properties,
                cascades: start..rom.cascades.len(),
                style: prepared.style,
                text_selectable: prepared.text_selectable,
            });
            *ordinal += 1;
            self.bake_row_columns(&child, &node.children, rom)?;
        }
        Ok(())
    }

    fn expand_row_archetype(
        &mut self,
        scope: &Scope<'_>,
        nodes: &[Node],
        rom: &RowArchetype<'_>,
        index: &mut usize,
        out: &mut Vec<Desired>,
    ) -> Checked<()> {
        let row_key = scope.row_key.filter(|_| nodes.len() == 1);
        for node in nodes {
            self.visit(node.span)?;
            let baked = &rom.nodes[*index];
            *index += 1;
            let (identity, public_key) =
                self.child_identity(scope, nodes, node, row_key, baked.ordinal)?;
            let mut rules = StyleRules::default();
            for cascade in &rom.cascades[baked.cascades.clone()] {
                let start = rules.props.len();
                rules
                    .props
                    .extend_from_slice(&rom.properties[cascade.properties.clone()]);
                rules.track(
                    start,
                    cascade.rule,
                    Arc::clone(&cascade.selector),
                    &node.tag,
                    &baked.style,
                    None,
                );
            }
            rules.finish(&mut []);
            let mut children = Vec::with_capacity(node.children.len());
            if !node.children.is_empty() {
                let child = scope.boxed_child(SmolStr::default());
                self.expand_row_archetype(&child, &node.children, rom, index, &mut children)?;
            }
            out.push(Desired {
                node: MountedNode {
                    identity,
                    owner: scope.instance.filter(|&id| Some(id) != self.root_owner),
                    tag: node.tag.clone(),
                    span: node.span,
                    props: rom.properties[baked.properties.clone()].to_vec(),
                    rules,
                    input_role: scope.input_role.map(Into::into),
                    focus_request: None,
                    style: baked.style.clone(),
                    forced: None,
                    active: Vec::new(),
                    effects: None,
                    text_edit: None,
                    text_selectable: baked.text_selectable,
                    max_string_bytes: None,
                    writes: WriteBindings::new(),
                    host_container: false,
                    button_container: false,
                    presence: None,
                    controller_outputs: Box::new([]),
                },
                seeds: Vec::new(),
                children,
                positional: scope.positional && node.authored_id().is_none(),
                conditional_children: false,
                controller_children_mounted: None,
                publication_anchor: Default::default(),
                link_scope: scope.link_scope,
                public_key,
                has_links: false,
                visual: None,
                attachment_endpoint: None,
                portal_endpoint: None,
                handlers: None,
                instance: scope.local_instance,
                virtual_viewport: None,
                virtual_row: None,
                choreography_site: None,
            });
        }
        Ok(())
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
        if let Some(max) = super::virtual_adapter::virtual_budget(node, "@bounded-max")? {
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
            let locals =
                loop_index(node).map(|name| (name, Expr::literal(UiValue::I64(index as i64))));
            let mut chain = scope.rows.clone();
            if scope.instance.is_some() {
                chain.push(value.clone());
            }
            let mut child = Scope {
                locals: locals.as_slice(),
                rows: chain,
                row_key: stable.then_some(&value),
                row: (item != "_").then_some(RowScope {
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
        styles.finish(&mut []);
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
            let (prop, runtime) = super::style::rule_property(tag, spec, &decl.tag);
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
                    let effect = effect.bind_inputs(|entry| self.bind_effect(scope, entry))?;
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
                .push(Property(runtime.into(), value, Some(decl.span)));
        }
        styles.track(start, rule, selector, tag, state, runtime);
        Ok(())
    }

    fn bind_effect(&mut self, scope: &Scope<'_>, entry: &Entry) -> Checked<BindingExpr> {
        let expr = self.bind(scope, entry)?;
        entry.span.ensure(
            expr.dependencies()
                .all(|path| !self.store.is_diagnostic_redacted(path)),
            "secret expression cannot control public topology or effects",
        )?;
        if expr.constant().is_none() {
            self.count_binding(entry.span)?;
        }
        Ok(expr.into())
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
            component.at_component_root,
        );
        let anchor = if let Some((_, _, entry, declaring_scope)) =
            props.iter().find(|(name, ..)| *name == "anchor")
        {
            self.read(declaring_scope.scope, entry)?
        } else if program.style_anchors {
            let mut state = NodeStyleState {
                theme: scope.theme.clone(),
                selector_id: node.text("@handle").map(Into::into),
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
            let mut rules = self.style_properties(&node.tag, node.span.file_id, &state, None)?;
            self.resolve_rtl(&node.tag, &selector_props, &mut state, &mut rules)?;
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
        out: &mut Vec<Desired>,
    ) -> Checked<()> {
        let mut prepared = self.prepare_element(scope, component, node, identity)?;
        let conditional_before = self.conditional_parts;
        let scoped = (prepared.anchor_wrapper.is_some()
            || prepared.desired.virtual_viewport.is_some())
        .then(|| {
            let mut scoped = Box::new(scope.clone());
            if let Some(anchor_wrapper) = prepared.anchor_wrapper {
                scoped.anchor_wrapper = anchor_wrapper;
            }
            if let Some(owner) = &prepared.desired.virtual_viewport {
                scoped.virtual_viewport_site = Some((node.span, owner.is_adapter()));
            }
            scoped
        });
        let scope = scoped.as_deref().unwrap_or(scope);
        let child_scope = (!prepared.child_values.is_empty()).then(|| {
            Box::new(Scope {
                locals: &prepared.child_values,
                theme_links: None,
                ..scope.child(scope.group.clone())
            })
        });
        let rtl = std::mem::replace(&mut self.rtl, prepared.desired.node.style.rtl);
        let children = self.children(
            child_scope.as_deref().unwrap_or(scope),
            &node.children,
            depth + 1,
        );
        self.rtl = rtl;
        prepared.desired.children = children?;
        prepared.desired.conditional_children = self.conditional_parts != conditional_before;
        self.finish_element(scope, node, prepared, out)
    }

    #[inline(never)]
    fn prepare_element(
        &mut self,
        scope: &Scope<'_>,
        component: &Scope<'_>,
        node: &Node,
        identity: Identity,
    ) -> Checked<Box<PreparedElement>> {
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
            component.at_component_root,
        );
        for &(field, entry, owner) in component.command_context {
            let key = command_context_name(field);
            effective.retain(|(name, ..)| command_context_name(name) != key);
            effective.push((field, false, entry, owner));
        }
        let mut style = NodeStyleState {
            theme: scope.theme.clone(),
            selector_id: node.text("@handle").map(Into::into),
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
        let mut focus_request = None;
        for (prop, binding, entry, declaring_scope) in effective {
            if prop == motion::FOCUS_REQUEST {
                focus_request = Some(Box::new(crate::store::EffectRead {
                    name: prop.into(),
                    expr: self.bind_effect(declaring_scope.scope, entry)?,
                    effect: crate::store::BindingEffect::Focus(scope.input_role.map(Into::into)),
                }));
                continue;
            }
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
                || node_metadata(prop)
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
            let route = if binding {
                self.input_route_for(declaring_scope.scope, entry).1
            } else {
                None
            };
            let explicit = entry.annotation.as_deref().and_then(commit_policy);
            let inherited = route.and_then(|route| route.policy);
            let mut commit = inherited_policy(entry.span, explicit, inherited)?.unwrap_or(commit);
            if let Some(pack_commit) = entry
                .annotation
                .as_deref()
                .and_then(|value| value.strip_prefix("@args-pack:"))
            {
                commit = commit_policy(pack_commit).unwrap_or_default();
            }
            let mut override_value = None;
            let mut writer = route;
            if forward_mode(entry).is_some() {
                let selected = self.forward_value(declaring_scope.scope, entry)?;
                if !selected.present {
                    continue;
                }
                writer = selected.writer;
                override_value = Some(selected.value);
                binding = writer.is_some();
                if let Some(policy) = writer.and_then(|route| route.policy) {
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
                let direct = writer.and_then(|route| match route.path.channel {
                    Some(channel) => self.store.project_channel(route.path.base, channel),
                    None => Some(route.path.base),
                });
                let path = entry.need(
                    direct.or_else(|| value.path()),
                    "cannot bind to a computed loop variable or other read-only scoped value",
                )?;
                self.check_write(path, entry.span)?;
                if let Some(domain) =
                    super::validation::WriteDomain::for_port(self.program, node, prop)
                    && !domain.accepts_destination(|value| {
                        (*value != Null || self.store.vector_projection(path).is_none())
                            && self.store.can_set_value(path, value)
                    })
                {
                    return Err(invalid(
                        entry.span,
                        format!("two-way write domain of `{prop}` is incompatible with its target"),
                    )
                    .into());
                }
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
            let runtime = spec.map_or(prop, |spec| spec.runtime_property(prop));
            props.push(Property(runtime.into(), value, Some(entry.span)));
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
        rules.finish(&mut []);
        self.resolve_rtl(&node.tag, &props, &mut style, &mut rules)?;
        if props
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
        let mut outputs = self.outputs(scope, node, spec);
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
            self.bind_output(
                node.span,
                &identity,
                *path,
                output,
                value,
                &mut controller_outputs,
            )?;
        }
        let handlers = self.element_handlers(scope, component, node)?;
        if handlers.is_some() {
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
        let seeds = {
            self.settle_theme_tokens()?;
            rules
                .props
                .iter()
                .chain(&props)
                .map(|Property(name, value, span)| match value {
                    PropertyValue::Bound(expr) => {
                        let max = max_string_bytes.unwrap_or(usize::MAX);
                        match self.store.evaluate_binding(expr, max) {
                            Ok(value) => Ok(Some(value)),
                            Err(crate::expr::EvalError::Arithmetic(fault))
                                if presentation_fault_fallback(&node.tag, name) =>
                            {
                                if expr
                                    .dependencies()
                                    .all(|path| !self.store.is_diagnostic_redacted(path))
                                {
                                    self.store.record_presentation_fault(fault);
                                }
                                Ok(None)
                            }
                            Err(crate::expr::EvalError::InvalidOperand)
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
                .collect::<Checked<Vec<_>>>()?
        };
        if let Some(layout) = program.type_tables.material_layout(&node.tag)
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
        let anchor_wrapper = if spec.is_some_and(|spec| !spec.parts().is_empty()) {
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
            Some(anchor_wrapper)
        } else {
            None
        };
        let public_key = node
            .text("key")
            .or_else(|| node.text("id"))
            .map(SmolStr::new)
            .or_else(|| {
                (scope.row_key.is_some()
                    && node.text("@handle").is_none()
                    && identity.ordinal.is_none())
                .then(|| identity.key.clone())
            });
        let mut endpoint = super::attachments::Endpoint::default();
        if program
            .attachments
            .owner_sites(node.span)
            .contains(&node.span)
        {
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
        outputs.retain(|(_, output, _)| output.source != "root");
        let desired = Desired {
            controller_children_mounted: None,
            publication_anchor: Default::default(),
            choreography_site: program.choreography.site(program, node, scope.instance),
            portal_endpoint: None,
            attachment_endpoint: (!endpoint.handles.is_empty() || endpoint.attachment.is_some())
                .then(|| Box::new(endpoint)),
            node: MountedNode {
                identity,
                owner: scope.instance.filter(|&id| Some(id) != self.root_owner),
                tag: node.tag.clone(),
                input_role: scope.input_role.map(Into::into),
                focus_request,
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
            children: Vec::new(),
            positional: scope.positional && node.authored_id().is_none(),
            conditional_children: false,
            link_scope: scope.link_scope,
            public_key,
            has_links,
            virtual_viewport,
            virtual_row: None,
            visual,
        };
        Ok(Box::new(PreparedElement {
            desired,
            child_values,
            anchor_wrapper,
            part_outputs: outputs,
        }))
    }

    #[inline(never)]
    fn finish_element(
        &mut self,
        scope: &Scope<'_>,
        node: &Node,
        prepared: Box<PreparedElement>,
        out: &mut Vec<Desired>,
    ) -> Checked<()> {
        let PreparedElement {
            mut desired,
            part_outputs,
            ..
        } = *prepared;
        if !part_outputs.is_empty() {
            let mut controller_outputs =
                std::mem::take(&mut desired.node.controller_outputs).into_vec();
            for (path, output, _) in &part_outputs {
                let value = self.part_output_value(&desired.children, output)?;
                self.bind_output(
                    node.span,
                    &desired.node.identity,
                    *path,
                    output,
                    value,
                    &mut controller_outputs,
                )?;
            }
            desired.node.controller_outputs = controller_outputs.into_boxed_slice();
        }
        let portal_opener = if node.flag("@portal-opener") {
            node.prop("anchor")
                .map(|entry| self.read(scope, entry))
                .transpose()?
        } else {
            None
        };
        desired.portal_endpoint =
            super::portal::Endpoint::read(self.program, node, scope.link_scope, portal_opener)?;
        if let Some(endpoint) = &mut desired.portal_endpoint {
            endpoint.inherit_scopes(
                std::iter::successors(scope.outer, |scope| scope.outer)
                    .map(|scope| scope.link_scope),
            );
        }
        out.push(desired);
        Ok(())
    }

    fn element_handlers(
        &mut self,
        scope: &Scope<'_>,
        component: &Scope<'_>,
        node: &Node,
    ) -> Checked<Option<Box<[Handler]>>> {
        let mut handlers = Vec::new();
        for handler in node
            .children
            .iter()
            .filter(|node| node.tag == "on" && !node.flag("@pack-event"))
        {
            let kind = fret_core::EventKind::named(handler.name()?);
            let ops = self.bind_handler(scope, handler)?;
            Handler::append_checked(&mut handlers, kind, ops, handler.span)?;
        }
        if forwards_rest(node) {
            for &(handler, declaring) in component.pack_handlers {
                let event = fret_core::EventKind::named(handler.name()?);
                let ops = self.bind_operations(declaring, &handler.children)?;
                Handler::append_checked(&mut handlers, event, ops, handler.span)?;
            }
        }
        self.finish_handlers(handlers, node.span)
    }

    fn bind_handler(&mut self, scope: &Scope<'_>, handler: &Node) -> Checked<Vec<Operation>> {
        let (values, bindings) = self.bind_event_locals(scope, handler, handler.span)?;
        let Some(ty) = self.program.type_tables.get(handler.span) else {
            handler
                .span
                .ensure(bindings.is_none(), "unlinked event payload")?;
            return self.bind_operations(scope, &handler.children);
        };
        let lexical = scope.with_bindings(&values);
        let mut ops = vec![Operation::Payload {
            bindings,
            ty,
            codec: self.program.type_tables.event_codec(handler.span),
            span: handler.span,
        }];
        ops.extend(self.bind_operations(&lexical, &handler.children)?);
        Ok(ops)
    }

    fn bind_event_locals<'h>(
        &mut self,
        scope: &Scope<'_>,
        handler: &'h Node,
        span: Span,
    ) -> Checked<(HandlerLocals<'h>, Option<PayloadBindings>)> {
        let mut locals = HandlerLocals::new();
        let mut positional = None;
        let mut fields = Vec::new();
        for (field, name) in event_binders(handler) {
            let instance = scope
                .instance
                .ok_or_else(|| invalid(span, "event payload requires a component instance"))?;
            let key = format_smolstr!("{}:{}:{name}", span.file_id, span.start);
            let path = self.scoped_local(instance, "event-payload", &key, span)?;
            locals.push((name, Expr::Direct(path)));
            if let Some(field) = field {
                fields.push((field.into(), path));
            } else {
                positional = Some(PayloadBindings::Positional(path));
            }
        }
        let bindings = if fields.is_empty() {
            positional
        } else {
            Some(PayloadBindings::Fields(fields.into_boxed_slice()))
        };
        Ok((locals, bindings))
    }

    fn bind_emit_payload(&mut self, scope: &Scope<'_>, op: &Node) -> Checked<EmitPayload> {
        if let Some(arg) = op.prop("arg") {
            return Ok(EmitPayload::Positional(Box::new(self.bind(scope, arg)?)));
        }
        let fields = emit_fields(op)
            .map(|(name, entry)| Ok((name.into(), self.bind(scope, entry)?)))
            .collect::<Checked<Vec<_>>>()?;
        if fields.is_empty() {
            return Ok(EmitPayload::Absent);
        }
        let record = Expr::record(fields);
        if self.program.sandbox.is_some() {
            self.program.check_limit(
                SandboxLimit::ExprOps,
                record.op_count(&mut |_| 1),
                op.span,
            )?;
        }
        Ok(EmitPayload::NamedFields(Box::new(record)))
    }

    fn bind_match_operation(&mut self, scope: &Scope<'_>, op: &Node) -> Checked<Operation> {
        let tests = match_tests(op)
            .map(|entry| self.bind(scope, entry))
            .collect::<Checked<Box<[_]>>>()?;
        let mut arms = Vec::with_capacity(op.children.len());
        for arm in &op.children {
            let pattern = self
                .program
                .type_tables
                .pattern(arm.span)
                .ok_or_else(|| invalid(arm.span, "unlinked event match arm"))?
                .clone();
            let mut captures = Vec::with_capacity(pattern.bindings().len());
            let operations = {
                let mut locals = HandlerLocals::new();
                for binding in pattern.bindings() {
                    let name = binding.name.as_str();
                    let instance = scope.instance.ok_or_else(|| {
                        invalid(
                            arm.span,
                            "event match binding requires a component instance",
                        )
                    })?;
                    let key = format_smolstr!("{}:{}:{name}", arm.span.file_id, arm.span.start);
                    let path = self.scoped_local(instance, "handler-match", &key, arm.span)?;
                    locals.push((name, Expr::Direct(path)));
                    captures.push(path);
                }
                let lexical = scope.with_bindings(&locals);
                self.bind_operations(&lexical, &arm.children)?
            };
            arms.push(MatchArm {
                pattern,
                captures: captures.into_boxed_slice(),
                operations,
            });
        }
        Ok(Operation::Match {
            tests,
            arms: arms.into_boxed_slice(),
            span: op.span,
        })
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
                && let Some(event) = template_event(op.require_arg(0)?)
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
                let (locals, bindings) = if let Some((handler, _)) = handler {
                    self.bind_event_locals(scope, handler, op.span)?
                } else {
                    (HandlerLocals::new(), None)
                };
                if let Some(ty) = self.program.type_tables.get(declaration.span) {
                    let value = self
                        .bind_emit_payload(&lexical, op)?
                        .into_expression()
                        .ok_or_else(|| invalid(op.span, "template event requires a payload"))?;
                    bound.push(Operation::ForwardPayload {
                        bindings,
                        ty,
                        value,
                        span: op.span,
                    });
                }
                if let Some((handler, caller)) = handler {
                    let handler_scope = caller.with_bindings(&locals);
                    bound.extend(self.bind_operations(&handler_scope, &handler.children)?);
                }
                continue;
            }
            let result = match op.tag.as_str() {
                "let" => {
                    let name = op.name()?;
                    let value = self.bind(&lexical, op.require_arg(1)?)?;
                    let path = if name == "_" {
                        None
                    } else {
                        let instance = scope.instance.ok_or_else(|| {
                            invalid(op.span, "handler let requires a component instance")
                        })?;
                        let key = format_smolstr!("{}:{}:{name}", op.span.file_id, op.span.start);
                        let path = self.scoped_local(instance, "handler-let", &key, op.span)?;
                        bindings.push((name, Expr::Direct(path)));
                        Some(path)
                    };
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
                        host_intent: Some(op.tag == "write-intent"),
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
                "event-match" => self.bind_match_operation(&lexical, op)?,
                "emit" => {
                    let target = op.require_arg(0)?;
                    Operation::Emit {
                        action: self.bind(&lexical, target)?,
                        dynamic: target.as_str().is_none()
                            || target.annotation.as_deref() == Some("@emit-dynamic"),
                        payload: self.bind_emit_payload(&lexical, op)?,
                        payload_type: self.program.type_tables.get(op.span),
                        span: op.span,
                    }
                }
                _ => return Err(invalid(op.span, "invalid event operation").into()),
            };
            bound.push(result);
        }
        Ok(bound)
    }
    fn finish_handlers(
        &mut self,
        mut handlers: Vec<Handler>,
        node_span: Span,
    ) -> Checked<Option<Box<[Handler]>>> {
        if handlers.is_empty() {
            return Ok(None);
        }
        let limits = self
            .program
            .sandbox
            .as_ref()
            .map_or_else(SandboxLimits::default, |sandbox| sandbox.policy.limits);
        for handler in &mut handlers {
            limits.check(
                SandboxLimit::EventOps,
                handler.blocks.iter().map(Vec::len).sum(),
                node_span,
            )?;
        }
        {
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
                Operation::Payload { bindings, .. },
                Operation::Emit { action, span, .. },
            ] => (bindings.as_ref(), action, *span),
            _ => return true,
        };
        if !self.store.reads_mount_input(action)
            && !action.dependencies().any(|path| {
                binder.is_some_and(|binder| binder.contains(path))
                    || self.store.privacy(path) == Some(crate::PathPrivacy::Secret)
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
                if matches!(name.as_str(), "border-width" | "radius") { continue; }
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
            if super::configuration::focus_link(name)
                && let Literal(UiValue::Object(reference)) = &entry.value
                && let Some(handle) = reference.get("@node-ref").and_then(UiValue::as_str)
            {
                let mut link = Expr::lexical_node_ref(scope.link_scope, handle);
                link.scope_node_refs(&mut self.node_ref_epoch);
                return Ok(PropertyValue::Literal(self.evaluate(&link, entry.span)?));
            }
            if name == "@focus-unavailable" {
                return Ok(PropertyValue::Literal(entry.literal().expect("static focus policy")));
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
            let conversion = spec.and_then(|spec| spec.property_coercion(name)).map(|spec| spec.conversion);
            let schema = PropSchema::lookup(tag, name).kind;
            let schema_kind = schema.value_kind().or_else(|| matches!(name, "translate-z" | "perspective").then_some(ValueKind::Length));
            let custom_kind = spec.and_then(|spec| spec.kind(name));
            let grid_tracks = crate::schema::grid_track_property(tag, name).is_some();
            let constant = if let Some(expr) = &override_value { expr.constant().cloned() }
                else { self.program.expression(entry).and_then(Expr::constant).cloned().or_else(|| entry.literal()) };
            let value = if let Some(value) = constant {
                if grid_tracks {
                    crate::expr::encode_grid_tracks(&value, self.program.string_limit().unwrap_or(usize::MAX))
                        .map_err(|error| invalid(entry.span, error.to_string()))?
                } else {
                    value
                }
            } else {
                let mut expr = match override_value { Some(expr) => expr, None => self.bind(scope, entry)? };
                if grid_tracks {
                    expr = expr.grid_tracks();
                    self.program.check_limit(SandboxLimit::ExprOps, expr.op_count(&mut |_| 1), entry.span)?;
                }
                if SemanticProperty::RELATIONS.iter().any(|field| field.name() == name) {
                    expr.scope_node_refs(&mut self.node_ref_epoch);
                }
                if binding
                    && let Some(PathAccess { base, channel: Some(channel) }) = expr.path_access() {
                    let id = entry.need(self.store.project_channel(base, channel), "unavailable vector binding")?;
                    expr = Expr::Direct(id);
                }
                expr.set_fallback(fallback);
                if expr.dependencies().next().is_some() || expr.self_metrics() != 0 {
                    if let Some(conversion) = conversion {
                        let sample = self.evaluate(&expr, entry.span)?;
                        entry.span.ensure(conversion.convert(&sample).is_some(), "invalid property unit conversion")?;
                        expr = expr.coerce_property(conversion);
                    } else if let Some(kind) = custom_kind.or(schema_kind) {
                        expr = expr.coerce(kind);
                    }
                    return Ok(PropertyValue::Bound(expr.into()));
                }
                match self.evaluate(&expr, entry.span) {
                    Err(issue) if presentation_fault_fallback(tag, name)
                        && matches!(issue.kind, crate::ValidationKind::Arithmetic(_)) =>
                        return Ok(PropertyValue::Bound(expr.into())),
                    result => result?,
                }
            };
            if let Some(conversion) = conversion {
                let value = entry.need(conversion.convert(&value), "invalid property unit conversion")?;
                return Ok(PropertyValue::Literal(value));
            }
            if spec.is_some_and(|spec| spec.is_row_key_property(name)) {
                entry.span.ensure(matches!(value, UiValue::Str(_) | UiValue::I64(_) | UiValue::U64(_) | Null), "property requires a RowKey")?;
            }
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
                        let message = if name == "line-height" {
                            if matches!(value, UiValue::Length(fret_core::layout::Length::Rem(_))) {
                                "invalid `line-height` value (`rem` is not supported for `line-height`; use pixel lengths, \"normal\", or a relative multiplier such as \"1.4x\")".to_owned()
                            } else {
                                "invalid `line-height` value (expected pixel length, \"normal\", or \"<ratio>x\" multiplier)".to_owned()
                            }
                        } else {
                            format!("invalid `{name}` value")
                        };
                        return Err(invalid(entry.span, message).into());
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
    fn resolve_rtl(
        &mut self,
        tag: &str,
        props: &[Property],
        state: &mut NodeStyleState,
        rules: &mut StyleRules,
    ) -> Checked<()> {
        if self.program.rtl_rules
            && let Some(property) = rules.direction(props)
        {
            self.settle_theme_properties(std::slice::from_ref(property))?;
            let rtl = match property
                .1
                .evaluate(self.store, self.program.string_limit())
                .as_str()
            {
                Some("rtl") => true,
                Some("ltr") => false,
                _ => self.rtl,
            };
            if std::mem::replace(&mut state.rtl, rtl) != rtl {
                rules.sync(tag, state, None, &mut []);
            }
        }
        Ok(())
    }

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
            node_ref_epoch: None,
            conditional_parts: 0,
            slot_outputs: FxHashMap::default(),
            active_slot_probes: FxHashSet::default(),
            measuring_output: None,
            virtual_adapters: None,
            instances: Instances::default(),
            previous_instances: None,
            staged_instances: None,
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

pub(super) fn node_metadata(field: &str) -> bool {
    super::portal::metadata(field)
        || field.starts_with("@export-part:")
        || field.starts_with("@fact:")
        || matches!(
            field,
            "@handle"
                | "@anchor"
                | "@input-seat"
                | "@site-key"
                | "@derived-key"
                | "@type"
                | "@index"
                | "@pattern"
                | motion::FOCUS_REQUEST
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
                | "@input-seat"
        )
}

pub(super) fn forwards_rest(node: &Node) -> bool {
    node.entries.iter().any(is_rest_marker)
        || matches!(
            node.tag.as_str(),
            "if" | "else-if" | "else" | "match" | "match-arm"
        ) && node.children.iter().any(forwards_rest)
}

pub(super) fn pack(entry: &Entry) -> bool {
    entry
        .annotation
        .as_deref()
        .is_some_and(|annotation| annotation.starts_with("@args-pack:"))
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
            | "@root"
            | "@choreography"
            | "style"
    )
}

pub(super) fn nested_match(arm: &Node) -> Option<&Node> {
    if arm.tag != "match-arm" || arm.text("@site-key").is_some() {
        return None;
    }
    let mut projections = arm.children.iter().filter(|node| projected_content(node));
    let next = projections.next()?;
    (next.tag == "match" && next.text("@site-key").is_none() && projections.next().is_none())
        .then_some(next)
}

pub(super) fn call_instance_child(node: &Node) -> bool {
    matches!(node.tag.as_str(), "on" | "@root" | "style" | "tokens")
}

pub(super) fn slot_arguments(node: &Node) -> impl Iterator<Item = &Entry> {
    node.entries.iter().filter(|entry| entry.field() != "part")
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

fn forward_mode(entry: &Entry) -> Option<(bool, Option<CommitPolicy>)> {
    let (omitted, policy) = entry
        .annotation
        .as_deref()?
        .strip_prefix("@forward:")?
        .split_once(':')?;
    Some((omitted == "default", commit_policy(policy)))
}

fn inherited_policy(
    span: Span,
    explicit: Option<CommitPolicy>,
    inherited: Option<CommitPolicy>,
) -> Checked<Option<CommitPolicy>> {
    span.ensure(
        explicit.zip(inherited).is_none_or(|(a, b)| a == b),
        "conflicting commit policies",
    )?;
    Ok(explicit.or(inherited))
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
) -> Option<(&'a [Node], Option<&'a Node>)> {
    if let Some(slot) = nodes
        .iter()
        .find(|node| node.slot_input() && node.name().ok() == Some(name))
    {
        return Some((&slot.children, Some(slot)));
    }
    (name == "default"
        && nodes
            .iter()
            .any(|node| !node.slot_input() && projected_content(node)))
    .then_some((nodes, None))
}

pub(super) type CallProperty<'a, T> = (&'a str, &'a Entry, T);
pub(super) type PropertyWinner<'a, T> = (&'a str, bool, &'a Entry, T);

pub(super) fn call_root_properties<'a, T: Copy + 'a>(
    call: &'a Node,
    scope: T,
) -> impl Iterator<Item = CallProperty<'a, T>> {
    call.entries
        .iter()
        .filter(|entry| call_root_property(entry))
        .map(move |entry| (entry.field(), entry, scope))
}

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
        if pack(entry) || command_context_name(field).is_some() {
            return None;
        }
        let name =
            use_argument(entry).or_else(|| matches!(field, "id" | "key").then_some(field))?;
        Some((name, entry, scope))
    });
    let pass_rest = forwards_rest(node);
    let rest = forwarded
        .iter()
        .copied()
        .filter(move |(_, entry, _)| pass_rest && !call_root_property(entry));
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
    at_root: bool,
) -> SmallVec<[PropertyWinner<'a, T>; 12]> {
    let inline = node
        .entries
        .iter()
        .map(|entry| (entry.field(), entry, scope));
    let rest = forwarded.iter().copied().filter(|(name, entry, _)| {
        if call_root_property(entry) {
            at_root
        } else {
            forwards_rest(node) && (node.tag != "render-slot" || parameter_name(name) != "id")
        }
    });
    let caller_classes = caller_classes
        .iter()
        .map(|&(entry, scope)| ("@caller-class", entry, scope));
    property_winners(&node.tag, inline.chain(rest).chain(caller_classes))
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

fn loop_index(node: &Node) -> Option<&str> {
    node.text("@index").filter(|name| *name != "_")
}

pub(super) fn match_tests(node: &Node) -> impl Iterator<Item = &Entry> {
    node.entries
        .iter()
        .filter(|entry| entry.field() == "test" || entry.name.is_none())
}

pub(super) fn match_arms(node: &Node) -> impl Iterator<Item = &Node> {
    node.children.iter().filter(|arm| arm.tag == "match-arm")
}

pub(super) fn pattern_binders(arm: &Node) -> impl Iterator<Item = &str> {
    arm.entries
        .iter()
        .filter(|entry| entry.field() == "@pattern-binder")
        .filter_map(Entry::as_str)
}

pub(super) fn event_binders(node: &Node) -> impl Iterator<Item = (Option<&str>, &str)> {
    let positional = node.text("@event-binder").map(|name| (None, name));
    let fields = node.entries.iter().filter_map(|entry| {
        let field = entry.field().strip_prefix("@bind:")?;
        Some((Some(field), entry.as_str()?))
    });
    positional
        .into_iter()
        .chain(fields)
        .filter(|(_, name)| *name != "_")
}

pub(super) fn emit_fields(op: &Node) -> impl Iterator<Item = (&str, &Entry)> {
    op.entries
        .iter()
        .filter_map(|entry| Some((entry.field().strip_prefix("@arg:")?, entry)))
}

pub(super) fn template_event(target: &Entry) -> Option<&str> {
    if target.annotation.as_deref() == Some("@emit-dynamic") {
        return None;
    }
    let PropExpr::Expression(name) = &target.value else {
        return None;
    };
    name.strip_prefix("self::")
}
