use std::sync::Arc;

use fret_core::text::TextEditConfig;
use fret_core::{NodeId, PseudoState, TreeId, WriteBinding};
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;
use smol_str::{SmolStr, format_smolstr};

use super::configuration::{EventConfig, focus_link};
use super::manifest::ManifestBody;
use super::semantics::SemanticProperty;
use super::style::{
    Rule, Theme, coerce_kind, parse_literal, prop_name, selector_state, text_input_multiline,
    valid_authored_value, validate_authored_name,
};
use super::{
    CompiledModule, CustomTagSpec, Desired, ExprMode, Identity, MountedNode, NodeStyleState,
    Property, PropertyValue, Template, WriteBindings, canonical_property, is_flow,
};
use crate::blueprint::{
    BlueprintEntry as Entry, BlueprintManifest, BlueprintNode as Node, Parsed as Result, PropExpr,
    SourceSpan as Span, SpanCheck, UiBlueprint, commit_policy, fail, invalid, typed_property,
    use_argument,
};
use crate::expr::CompiledExpr as Expr;
use crate::macros::accessors;
use crate::motion;
use crate::motion::Effect;
use crate::sandbox::{Checked, Sandbox, SandboxLimit};
use crate::schema::{PropSchema, PropType, edge_targets};
use crate::store::{BindingExpr, Computed, DataStore, Definitions, Extern};
use crate::value::{
    MountId, PathId, PathOrigin, PathPrivacy, UiValue, ValueKey, ValueKind, is_system_token,
    row_field, row_key, token_path,
};
use PropExpr::{Asset, Binding, Expression, Literal, Localize, Token};
use UiValue::{Bool, List, Null};

type TagSpec = Option<CustomTagSpec>;

#[derive(Default)]
struct CompileScope<'a> {
    template_depth: Option<usize>,
    validate: bool,
    locals: SmallVec<[&'a str; 4]>,
}

pub(crate) fn extract_manifest(source: &UiBlueprint) -> Result<BlueprintManifest> {
    let mut program = CompiledModule::default();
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
        let Some(multiline) = text_input_multiline(&self.tag) else {
            return Ok(None);
        };
        let mut config = TextEditConfig::default().with(|config| config.multiline = multiline);
        for entry in self.entries.iter() {
            let (name, bound) = prop_name(&self.tag, entry.field());
            let option = match name {
                "multiline" => &mut config.multiline,
                "primary-enter-submit" => &mut config.submit_on_primary_enter,
                _ => continue,
            };
            match (bound, &entry.value) {
                (false, Literal(Bool(value))) => *option = *value,
                _ => return fail(entry.span, format!("`{name}` requires a literal boolean")),
            }
        }
        Ok(Some(config))
    }
}

impl CompiledModule {
    fn index_declarations(&mut self, source: &UiBlueprint, validate: bool) -> Result<()> {
        self.manifest
            .bodies
            .reserve_exact(source.declarations.len());
        for (index, node) in source.declarations.iter().enumerate() {
            let template = if node.tag == "template" {
                let name = source.qualified(node)?;
                let previous = self
                    .templates
                    .insert(name.as_ref().into(), Template::Source(index));
                node.span
                    .ensure(!validate || previous.is_none(), "duplicate template")?;
                Some(name)
            } else {
                if matches!(node.tag.as_str(), "state" | "computed") {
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

    pub(super) fn lower(
        source: Arc<UiBlueprint>,
        custom_tags: &[CustomTagSpec],
        sandbox: Option<Sandbox>,
    ) -> Checked<Self> {
        let keyframes = motion::keyframes(&source, sandbox.as_ref())?;
        let mut program = Self {
            source: source.clone(),
            sandbox,
            custom_tags: custom_tags.to_vec(),
            ..Self::default()
        };
        program.index_declarations(&source, true)?;
        for (index, node) in source.declarations.iter().enumerate() {
            if node.tag == "template" {
                continue;
            }
            program.compile_declaration(&source, node, index, true)?;
            let qualify = || source.qualified(node).map(SmolStr::from);
            match node.tag.as_str() {
                "style" | "tokens" => program.base.add(&source, node, &keyframes)?,
                "theme" => {
                    let name = qualify()?;
                    if let Some(entry) = node.prop("color-scheme") {
                        let slot = match entry.as_str() {
                            Some("light") => 0,
                            Some("dark") => 1,
                            _ => {
                                return Err(invalid(
                                    entry.span,
                                    "color-scheme must be light or dark",
                                )
                                .into());
                            }
                        };
                        entry.span.ensure(
                            program.sandbox.is_none(),
                            "system theme selection is host-owned",
                        )?;
                        entry.span.ensure(
                            program.color_schemes[slot].is_none(),
                            "duplicate system theme selection",
                        )?;
                        program.color_schemes[slot] = Some(name.clone());
                    }
                    let target = program.themes.entry(name).or_default();
                    for child in node.children.iter().filter(|child| child.tag != "import") {
                        target.add(&source, child, &keyframes)?;
                    }
                }
                "state" | "computed" => {
                    let path = qualify()?;
                    let computed = node.tag == "computed";
                    let entry = node.require_arg(1)?;
                    let is_expr = !matches!(entry.value, Literal(_) | Asset(_));
                    entry
                        .span
                        .ensure(!computed || is_expr, "expected a computed expression")?;
                    program.definitions.push((path, entry.clone(), computed));
                }
                "extern" => {
                    let entry = node.require_arg(1)?;
                    let kind = entry.as_str().and_then(ValueKind::named);
                    let kind = entry.need(kind, "unknown extern value kind")?;
                    let access = node.prop("read-only").map(|entry| &entry.value);
                    let contract = Extern {
                        kind,
                        read_only: matches!(access, Some(Literal(Bool(true)))),
                    };
                    let previous = program
                        .externs
                        .insert(node.name()?.into(), (contract, node.span));
                    node.span.ensure(
                        previous.is_none_or(|(old, _)| old == contract),
                        "conflicting extern declarations",
                    )?;
                }
                "action" => {
                    program.actions.insert(node.name()?.into());
                }
                "import" | "keyframes" => {}
                _ => return Err(invalid(node.span, "unknown top-level declaration").into()),
            }
        }
        let sheets = std::iter::once(&program.base).chain(program.themes.values());
        let mut attrs = FxHashSet::default();
        for layer in sheets {
            layer.sheet.selector_attrs(&mut attrs);
            program.rtl_rules |= layer.sheet.uses_rtl();
        }
        program.selector_attrs = Arc::new(attrs);
        let names: Vec<_> = program.templates.keys().cloned().collect();
        for name in &names {
            program.compile_template(name, Span::default(), 1)?;
        }
        Ok(program)
    }

    pub(super) fn system_theme(
        &self,
        store: &DataStore,
        (tree, surface): (TreeId, NodeId),
    ) -> Option<&SmolStr> {
        if self.color_schemes.iter().all(Option::is_none) {
            return None;
        }
        let path = store.surface_environment_path(tree, surface, "$env.color-scheme")?;
        if store.origin(path) != Some(PathOrigin::Token)
            || store.privacy(path) == Some(PathPrivacy::Secret)
        {
            return None;
        }
        match store.get(path)?.as_str()? {
            "light" => self.color_schemes[0].as_ref(),
            "dark" => self.color_schemes[1].as_ref(),
            _ => None,
        }
    }

    pub(super) fn uses_surface_environment(&self) -> bool {
        self.color_schemes.iter().any(Option::is_some)
            || crate::environment::NAMES
                .iter()
                .any(|name| self.symbols.id(name).is_some())
    }

    fn expression_key(entry: &Entry) -> Option<(ExprMode, &SmolStr)> {
        Some(match &entry.value {
            Expression(text) if entry.field().starts_with("bind:") => (ExprMode::Target, text),
            Expression(text) => (ExprMode::Code, text),
            Binding(text) => (ExprMode::Text, text),
            Localize(text) => (ExprMode::Localize, text),
            _ => return None,
        })
    }

    pub(crate) fn expression(&self, entry: &Entry) -> Option<&Expr> {
        let (mode, text) = Self::expression_key(entry)?;
        self.expressions.get(&(mode, text.clone()))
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
        if node.tag != "import" {
            let mut body = std::mem::take(&mut self.manifest.bodies[index]);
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
        for node in nodes {
            self.compile_node(source, node, &mut body, &mut scope, depth)?;
        }
        self.manifest.bodies[index] = body;
        Ok(())
    }

    fn compile_entry(&mut self, entry: &Entry) -> Checked<()> {
        if let Token(name) = &entry.value {
            self.check_limit(SandboxLimit::ExprOps, 1, entry.span)?;
            self.symbols.intern(name);
        } else if let Some((mode, text)) = Self::expression_key(entry) {
            let key = (mode, text.clone());
            if !self.expressions.contains_key(&key) {
                let expr = entry
                    .compile(|path| self.symbols.intern(path))?
                    .expect("expression syntax");
                if self.sandbox.is_some() {
                    self.check_limit(SandboxLimit::ExprOps, expr.op_count(&mut |_| 1), entry.span)?;
                }
                self.expressions.insert(key, expr);
            }
        }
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
        let parameter = if scope.template_depth == Some(depth) {
            body.parameter_node(node)
        } else {
            None
        };
        for entry in &*node.entries {
            let default = parameter.and_then(|(index, value)| {
                value
                    .filter(|value| std::ptr::eq(*value, entry))
                    .map(|_| index)
            });
            self.compile_entry(entry)?;
            body.entry(self, source, entry, &scope.locals, default)?;
            if let Some(index) = default {
                body.parameter_default(index, self.manifest_direct(source, entry, &scope.locals));
            }
        }
        if scope.template_depth.is_some() {
            if node.tag == "use" {
                let callee = source.qualified(node)?;
                if scope.validate {
                    self.compile_template(&callee, node.require_arg(0)?.span, depth + 1)?;
                }
                body.call(self, source, &callee, node, &scope.locals)?;
                let mut slot_exports = FxHashMap::<&str, SmallVec<[&str; 4]>>::default();
                if let Some(Template::Source(index) | Template::Compiled(index)) =
                    self.templates.get(callee.as_ref())
                {
                    let mut pending: SmallVec<[_; 8]> =
                        source.declarations[*index].children.iter().collect();
                    while let Some(part) = pending.pop() {
                        if part.tag == "slot" {
                            slot_exports
                                .entry(part.name()?)
                                .or_default()
                                .extend(part.entries.iter().filter_map(use_argument));
                        } else if part.tag == "use" {
                            continue;
                        }
                        pending.extend(&part.children);
                    }
                }
                if scope.validate {
                    self.validate_element(node)?;
                    validate_flow_keys(&node.children)?;
                }
                for child in &node.children {
                    let local_count = scope.locals.len();
                    let slot = if child.tag == "slot" {
                        child.name()?
                    } else {
                        "default"
                    };
                    if let Some(exports) = slot_exports.get(slot) {
                        scope.locals.extend(exports.iter().copied());
                    }
                    self.compile_node(source, child, body, scope, depth + 1)?;
                    scope.locals.truncate(local_count);
                }
                return Ok(());
            }
            if scope.validate {
                self.validate_element(node)?;
            }
        }
        let local_count = scope.locals.len();
        if node.tag == "for" {
            scope.locals.extend(node.text("item"));
            scope.locals.push("index");
        }
        if scope.validate {
            validate_flow_keys(&node.children)?;
        }
        for child in &node.children {
            self.compile_node(source, child, body, scope, depth + 1)?;
        }
        scope.locals.truncate(local_count);
        Ok(())
    }

    accessors! {
        fn check_limit(&self, kind: SandboxLimit, count: usize, span: Span) -> Checked<()> =
            self.sandbox.as_ref().map_or(Ok(()), |sandbox| sandbox.policy.limits.check(kind, count, span));
        fn string_limit(&self) -> Option<usize> = Some(self.sandbox.as_ref()?.policy.limits.max_string_bytes);
        fn intern(&self, store: &mut DataStore, namespace: Option<&MountId>, path: &str,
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
        fn theme(&self, name: &str, span: Span) -> Result<&Theme> = self.themes.get(name)
            .ok_or_else(|| invalid(span, format!("unknown theme `{name}`")));
        pub(super) fn custom_tag(&self, tag: &str) -> Option<CustomTagSpec> = self.custom_tags.iter()
            .copied().find(|spec| spec.tag == tag);
        fn for_source<'a>(&'a self, node: &'a Node) -> Option<(&'a str, &'a str)> = {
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
            .any(|rule| rule.properties.iter().any(|(node, _)| node.tag == "anchor" || focus_link(&node.tag) || SemanticProperty::RELATIONS.iter().any(|field| node.tag == field.name())));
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
        if let Some(spec) = self.custom_tag(&node.tag) {
            spec.validate(self, node)?;
        }
        for entry in node.entries.iter() {
            let span = entry.span;
            if !is_flow(&node.tag)
                && let Some(name) = &entry.name
            {
                validate_authored_name(canonical_property(&node.tag, name), span)?;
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
                        self.expression(entry).and_then(Expr::direct_path),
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
    accessors! {
        pub(super) fn install_tokens(&self, names: &[SmolStr], store: &mut DataStore, namespace: &MountId, previous: &FxHashSet<PathId>) -> Checked<FxHashSet<PathId>> = {
            let mut active: FxHashMap<_, _> = self.base.token_entries().collect();
            for name in names {
                active.extend(self.theme(name, Span::default())?.token_entries());
            }
            let mut seen = FxHashSet::default();
            for (&name, &entry) in &active {
                let path = self.intern(store, Some(namespace), name, PathOrigin::Token, entry.span)?;
                let _ = store.set(path, self.resolve_token(entry, |name| active.get(name).copied())?);
                seen.insert(path);
            }
            for &id in previous.difference(&seen) { store.reset_source(id); }
            Ok(seen)
        };
        fn scoped_token(&self, theme: &str, names: &[SmolStr], path: &str) -> Result<UiValue> = {
            let layers = std::iter::once(theme).chain(names.iter().rev().map(SmolStr::as_str));
            let find = |name: &str| layers.clone().filter_map(|theme| self.themes.get(theme))
                .chain(std::iter::once(&self.base)).find_map(|layer| layer.tokens.get(name));
            find(path).map_or(Ok(Null), |entry| self.resolve_token(entry, find))
        };
        fn resolve_token<'a>(&self, entry: &'a Entry, find: impl Fn(&str) -> Option<&'a Entry>) -> Result<UiValue> = {
            let mut entry = entry;
            let mut seen = FxHashSet::default();
            while let Token(token) = &entry.value {
                let canonical = self.source.canonical_token(entry.span.file_id, token);
                let (name, next) = if let Some(next) = find(&canonical) {
                    (canonical.as_ref(), next)
                } else {
                    (token.as_str(), find(token).ok_or_else(|| invalid(entry.span, format!("unknown theme token `{canonical}`")))?)
                };
                entry.span.ensure(seen.insert(SmolStr::new(name)), "theme token dependency cycle")?;
                entry = next;
            }
            entry.need(entry.literal(), "expected a token literal")
        };
    }
}

#[derive(Debug, Default)]
pub(super) struct Scope<'a> {
    outer: Option<&'a Self>,
    group: SmolStr,
    theme: Option<&'a str>,
    row_key: Option<&'a ValueKey>,
    link_scope: usize,
    positional: bool,
    locals: &'a [(&'a str, Expr)],
    row: Option<RowScope<'a>>,
    slots: Option<(&'a Self, &'a [Node])>,
    forwarded: &'a [(&'a str, &'a Entry)],
    caller_class: Option<&'a Entry>,
    skip_named_slots: bool,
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

enum Local<'a> {
    Expr(&'a Expr),
    Row(RowScope<'a>),
}

impl<'a> Scope<'a> {
    accessors! {
        fn child(&'a self, group: SmolStr) -> Self = Self {
            outer: Some(self), group, theme: self.theme, slots: self.slots, positional: self.positional,
            link_scope: self.link_scope, ..Self::default()
        };
        fn lookup<'p>(&self, path: &'p str) -> Option<(Local<'_>, &'p str)> = {
            if token_path(path) { return None; }
            let (head, fields) = path.split_once('.').unwrap_or((path, ""));
            let value = std::iter::successors(Some(self), |scope| scope.outer).find_map(|scope| {
                scope.locals.iter().rfind(|(name, _)| *name == head).map(|(_, value)| Local::Expr(value))
                    .or_else(|| scope.row.filter(|row| row.item == head).map(Local::Row))
            })?;
            Some((value, fields))
        };
        fn project_slot(&self, name: &str) -> Option<(&'a Self, &'a [Node], bool)> = {
            let (caller, nodes) = self.slots?;
            if let Some(slot) = nodes.iter().find(|node| node.tag == "slot" && node.name().ok() == Some(name)) {
                return Some((caller, &slot.children, false));
            }
            (name == "default" && nodes.iter().any(|node| node.tag != "slot")).then_some((caller, nodes, true))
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
    pub(super) visits: usize,
    pub(super) bindings: usize,
    pub(super) link_scope: usize,
    pub(super) has_links: bool,
}
impl Expansion<'_> {
    fn bind(&mut self, scope: &Scope<'_>, entry: &Entry) -> Checked<Expr> {
        let program = self.program;
        let sandbox = program.sandbox.as_ref();
        let symbol = |id| program.symbols.resolve(id).expect("compiled symbol");
        let compiled = program.expression(entry);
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
            if let Some(slot) = name.strip_prefix("@slot:") {
                return Expr::literal(Bool(scope.project_slot(slot).is_some()));
            }
            if let Some((local, fields)) = scope.lookup(name) {
                return match local {
                    Local::Expr(expr) if fields.is_empty() => expr.clone(),
                    Local::Expr(expr) => expr.project(fields),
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
                        Expr::literal(row_field(row.value, fields).cloned().unwrap_or(Null))
                    }
                };
            }
            let file = entry.span.file_id;
            let (path, origin) = program
                .source
                .path_name(file, name, |p| program.local.contains(p));
            let global =
                matches!(origin, PathOrigin::Host | PathOrigin::Asset) || is_system_token(name);
            let theme = scope
                .theme
                .filter(|_| origin == PathOrigin::Token && !global);
            let resolved = self
                .intern(theme, !global, &path, origin, entry.span)
                .and_then(|path_id| {
                    if origin == PathOrigin::Token && path != name {
                        let fallback = self.intern(theme, true, name, origin, entry.span)?;
                        return Ok(Expr::coalesce(
                            Expr::Direct(path_id),
                            Expr::Direct(fallback),
                        ));
                    }
                    Ok(Expr::Direct(path_id))
                });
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
    accessors! {
        fn intern(&mut self, theme: Option<&str>, scoped: bool, path: &str, origin: PathOrigin, span: Span) -> Checked<PathId> = {
            if crate::environment::NAMES.contains(&path) {
                if let Some(sandbox) = &self.program.sandbox { sandbox.access(self.store, path, origin, false, span)?; }
                let (tree, surface) = self.surface;
                return Ok(self.store.surface_environment_path(tree, surface, path).expect("registered surface environment"));
            }
            let name = theme.map(|theme| format_smolstr!("$theme::{theme}::{path}"));
            let id = self.program.intern(self.store, scoped.then_some(self.namespace), name.as_deref().unwrap_or(path), origin, span)?;
            if let Some(theme) = theme && self.scoped_tokens.insert(id) {
                let _ = self.store.set(id, self.program.scoped_token(theme, self.themes, path)?);
            }
            Ok(id)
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
            let max_bytes = self.program.string_limit().unwrap_or(usize::MAX);
            self.store.evaluate(expr, max_bytes).map_err(|_| SandboxLimit::StringBytes.issue(max_bytes, span))
        };
        pub(super) fn install(&mut self, previous: &Definitions, writes: &FxHashSet<SmolStr>) -> Checked<Definitions> = {
            let program = self.program;
            let mut next = Definitions::default();
            for &id in &previous.externs { self.store.release_extern(id); }
            for (name, &(contract, span)) in &program.externs {
                let id = self.store.register_extern(name, contract).map_err(|_| invalid(span, format!("incompatible extern `{name}`")))?;
                next.externs.push(id);
            }
            let scope = Scope::default();
            let mut first_computed = None;
            let mut defaults = Vec::new();
            let mut changes = Vec::new();
            for (name, entry, computed) in &program.definitions {
                let path = program.intern(self.store, Some(self.namespace), name, PathOrigin::Local, entry.span)?;
                if *computed {
                    next.computed.insert(path);
                    first_computed.get_or_insert(entry.span);
                    let expr = self.bind(&scope, entry)?;
                    let mut computed = Computed::new(expr, program.string_limit(), entry.span);
                    computed.authored = true;
                    changes.push((path, Some(computed)));
                } else {
                    next.state.insert(path);
                    defaults.push((path, entry, writes.contains(name)));
                }
            }
            for &id in previous.state.difference(&next.state) { self.store.reset_source(id); }
            changes.extend(previous.computed.difference(&next.computed).map(|&id| (id, None)));
            self.store
                .replace_computed_internal(changes)
                .map_err(|error| invalid(first_computed.unwrap_or_default(), error.to_string()))?;
            defaults.retain(|&(path, entry, write)| {
                if !write && self.store.is_initialized(path) { return false; }
                if let Some(value) = entry.literal() { let _ = self.store.set(path, value); return false; }
                true
            });
            for (path, entry, _) in defaults {
                self.store.settle(Some(&next.computed))?;
                let expr = self.bind(&scope, entry)?;
                let value = self.evaluate(&expr, entry.span)?;
                let _ = self.store.set(path, value);
            }
            Ok(next)
        };
        fn read(&mut self, scope: &Scope<'_>, entry: &Entry) -> Checked<UiValue> = {
            let expr = self.bind(scope, entry)?;
            self.watched.extend(expr.dependencies());
            self.evaluate(&expr, entry.span)
        };
        pub(super) fn children(&mut self, scope: &Scope<'_>, nodes: &[Node], depth: usize) -> Checked<Vec<Desired>> = {
            let mut out = Vec::new();
            self.expand(scope, nodes, &mut out, depth)?;
            let mut seen = FxHashSet::default();
            for Desired { node, .. } in &out {
                let key = &node.identity;
                node.span.ensure(key.ordinal.is_some() || seen.insert(key), "duplicate sibling key")?;
            }
            Ok(out)
        };
    }
    fn expand(
        &mut self,
        scope: &Scope<'_>,
        nodes: &[Node],
        out: &mut Vec<Desired>,
        depth: usize,
    ) -> Checked<()> {
        let mut ordinals = FxHashMap::<&str, usize>::default();
        let row_key = scope.row_key.filter(|_| nodes.len() == 1);
        let program = self.program;
        let mut loops = FxHashMap::default();
        for node in nodes.iter().filter(|n| n.tag == "for" && n.key().is_none()) {
            if let Some(key) = program.for_source(node) {
                *loops.entry(key).or_insert(0_usize) += 1;
            }
        }
        let mut branch = None;
        for node in nodes {
            if node.tag == "param" || scope.skip_named_slots && node.tag == "slot" {
                continue;
            }
            self.visit(node.span)?;
            self.program
                .check_limit(SandboxLimit::Depth, depth, node.span)?;
            let tag = node.tag.as_str();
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
            let key = node.key().map(SmolStr::new).or_else(|| {
                row_key.filter(|_| !flow).map(|key| match key {
                    ValueKey::Str(text) => text.as_ref().into(),
                    ValueKey::I64(value) => format_smolstr!("{value}"),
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
            let source = &program.source;
            let theme = node
                .text("theme")
                .map(|name| source.canonical_name(node.span.file_id, name));
            let theme = theme.as_deref().or(scope.theme);
            let mut child = Scope {
                theme,
                ..scope.child(SmolStr::default())
            };
            if !flow {
                out.push(self.element(&child, scope, node, identity, depth)?);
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
            let mut children = node.children.as_slice();
            match tag {
                "if" | "else-if" | "else" => {
                    child.forwarded = scope.forwarded;
                    child.caller_class = scope.caller_class;
                }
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
                    )?;
                    continue;
                }
                "use" => {
                    self.expand_use(scope, child, node, out, depth + 1)?;
                    continue;
                }
                _ => {
                    let projected = scope.project_slot(node.name()?);
                    let (caller, projected, skip_named_slots) =
                        projected.unwrap_or((scope, children, false));
                    let values = node
                        .entries
                        .iter()
                        .filter_map(|entry| Some((use_argument(entry)?, entry)))
                        .map(|(name, entry)| Ok((name, self.bind(scope, entry)?)))
                        .collect::<Checked<SmallVec<[_; 2]>>>()?;
                    child.outer = Some(caller);
                    child.slots = caller.slots;
                    if values.is_empty() {
                        child.link_scope = caller.link_scope;
                    }
                    child.skip_named_slots = skip_named_slots;
                    child.locals = &values;
                    children = projected;
                    self.expand(&child, children, out, depth + 1)?;
                    continue;
                }
            };
            self.expand(&child, children, out, depth + 1)?;
        }
        Ok(())
    }
    fn condition(&mut self, scope: &Scope<'_>, entry: &Entry) -> Checked<bool> {
        match self.read(scope, entry)? {
            Bool(value) => Ok(value),
            Null => Ok(false),
            _ => Err(invalid(entry.span, "condition must resolve to a boolean").into()),
        }
    }

    fn expand_use(
        &mut self,
        caller: &Scope<'_>,
        frame: Scope<'_>,
        call: &Node,
        out: &mut Vec<Desired>,
        depth: usize,
    ) -> Checked<()> {
        let template = self
            .program
            .template(&self.program.source.qualified(call)?, call.span)?;
        let params = || template.iter().filter(|node| node.tag == "param");
        let explicit = params().next().is_some();
        let rest = template.iter().any(forwards_rest);
        let mut values = SmallVec::<[_; 4]>::new();
        let mut forwarded = SmallVec::<[_; 4]>::new();
        for entry in call.entries.iter() {
            let Some(name) = use_argument(entry) else {
                continue;
            };
            if params().any(|param| param.name().ok() == Some(name))
                || !explicit && !rest
                || name == "class"
            {
                values.push((name, self.bind(caller, entry)?));
            } else if rest {
                forwarded.push((name, entry));
            } else {
                return Err(invalid(entry.span, format!("unknown argument `{name}`")).into());
            }
        }
        for param in params() {
            let name = param.name()?;
            if values.iter().any(|&(existing, _)| existing == name) {
                continue;
            }
            let scope = Scope {
                locals: &values,
                theme: frame.theme,
                ..Scope::default()
            };
            let entry = param.arg(1).or_else(|| param.prop("default"));
            let value =
                entry.map_or_else(|| Ok(Expr::literal(Null)), |entry| self.bind(&scope, entry))?;
            values.push((name, value));
        }
        let frame = Scope {
            locals: &values,
            outer: None,
            slots: Some((caller, &call.children)),
            link_scope: self.new_link_scope(),
            forwarded: &forwarded,
            caller_class: call.prop("class"),
            ..frame
        };
        self.expand(&frame, template, out, depth)
    }
    fn rows(
        &mut self,
        scope: &Scope<'_>,
        node: &Node,
        out: &mut Vec<Desired>,
        depth: usize,
        stable: bool,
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
            let locals = [("index", Expr::literal(UiValue::I64(index as i64)))];
            let child = Scope {
                locals: &locals,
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
                ..scope.child(group)
            };
            self.expand(&child, &node.children, out, depth)?;
        }
        Ok(())
    }
    pub(super) fn style_properties(
        &mut self,
        tag: &str,
        file: u32,
        state: &NodeStyleState,
    ) -> Checked<Vec<Property>> {
        let program = self.program;
        let namespace = program.source.namespace(file);
        let spec = program.custom_tag(tag);
        let theme = state.theme.as_deref();
        let names = self.themes.iter().map(SmolStr::as_str).chain(theme);
        let sheets =
            std::iter::once(&program.base).chain(names.filter_map(|name| program.themes.get(name)));
        let mut rules: SmallVec<[(usize, &Rule); 8]> = SmallVec::new();
        for sheet in sheets {
            sheet.sheet.matching(tag, state, namespace, &mut rules);
        }
        rules.sort_by_key(|(_, rule)| rule.selector.specificity);
        let scope = Scope {
            theme,
            ..Scope::default()
        };
        let mut props = Vec::new();
        for (_, rule) in rules {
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
                        let effect = effect.resolve(|entry| self.read(&scope, entry))?;
                        PropertyValue::Declaration(entries, effect)
                    }
                    None => self.property(
                        &scope,
                        prop,
                        decl.require_arg(0)?,
                        spec,
                        decl.text("fallback"),
                    )?,
                };
                props.push(Property(
                    prop.into(),
                    value,
                    rule.selector.states,
                    Some(decl.span),
                ));
            }
        }
        Ok(props)
    }

    fn element(
        &mut self,
        scope: &Scope<'_>,
        component: &Scope<'_>,
        node: &Node,
        identity: Identity,
        depth: usize,
    ) -> Checked<Desired> {
        let mut props = Vec::new();
        let key = node.key();
        let text_selectable = node.text_selectable()?;
        let text_edit = node.text_edit_config()?;
        let spec = self.program.custom_tag(&node.tag);
        let mut style = NodeStyleState {
            theme: scope.theme.map(Into::into),
            selector_id: key.map(Into::into),
            part: node.text("part").map(Into::into),
            rtl: self.rtl,
            ..NodeStyleState::default()
        };
        let mut writes = WriteBindings::new();
        let sandbox = self.program.sandbox.as_ref();
        let commit = node
            .text("commit")
            .and_then(commit_policy)
            .unwrap_or_default();
        let caller = component.slots.map(|(caller, _)| caller).unwrap_or(scope);
        let inline = node
            .entries
            .iter()
            .map(|entry| (entry.field(), entry, scope));
        let rest = component
            .forwarded
            .iter()
            .filter(|_| forwards_rest(node))
            .map(|&(name, entry)| (name, entry, caller));
        let additional_class = component
            .caller_class
            .map(|entry| ("@caller-class", entry, caller));
        for (field, entry, scope) in inline.chain(rest).chain(additional_class) {
            if is_rest_marker(entry) {
                continue;
            }
            if matches!(
                field,
                "id" | "key" | "commit" | "theme" | "fallback" | "when"
            ) || text_edit.is_some() && matches!(field, "multiline" | "primary-enter-submit")
                || node.tag == "text" && field == "selectable"
            {
                continue;
            }
            let (prop, binding) = prop_name(&node.tag, field);
            let value = if !binding
                && let Some(effect) = Effect::inline(&self.program.source, node, prop, entry)?
            {
                PropertyValue::Declaration(Arc::from([self.program.effect_entry(entry)?]), effect)
            } else {
                self.property(scope, prop, entry, spec, node.text("fallback"))?
            };
            if binding {
                let path = entry.need(
                    value.path(),
                    "cannot bind to a computed loop variable or other non-writable scoped value",
                )?;
                let source = self.store.row_source_path(path);
                let name = self.store.resolve_path(source).unwrap_or_default();
                if let Some(sandbox) = sandbox
                    && let Some(origin) = self.store.origin(path)
                {
                    sandbox.access(self.store, name, origin, true, entry.span)?;
                }
                entry
                    .span
                    .ensure(self.store.is_writable(path), "binding path is read-only")?;
                let commit = if prop == "open" {
                    fret_core::CommitPolicy::Change
                } else {
                    commit
                };
                writes.push((prop.into(), WriteBinding { path, commit }));
            }
            props.push(Property(
                prop.into(),
                value,
                PseudoState::empty(),
                Some(entry.span),
            ));
        }
        let max_string_bytes = self.program.string_limit();
        selector_state(
            self.program,
            self.store,
            &props,
            max_string_bytes,
            &mut style,
        );
        let rules = self.style_properties(&node.tag, node.span.file_id, &style)?;
        let event = EventConfig::read(self.program, self.store, &props, max_string_bytes, true)?;
        if sandbox.is_some() {
            self.check_edge_bindings(props.iter().chain(&rules))?;
        }
        writes.sort_by(|(left, _), (right, _)| left.cmp(right));
        let seeds = if max_string_bytes.is_some() {
            rules
                .iter()
                .take_while(|prop| prop.2.is_empty())
                .chain(&props)
                .chain(rules.iter().skip_while(|prop| prop.2.is_empty()))
                .map(|Property(_, value, _, span)| match value {
                    PropertyValue::Bound(expr) => self
                        .store
                        .evaluate_binding(expr, max_string_bytes.unwrap_or(usize::MAX))
                        .map(Some)
                        .map_err(|_| {
                            SandboxLimit::StringBytes.issue(
                                max_string_bytes.unwrap_or(usize::MAX),
                                span.unwrap_or_default(),
                            )
                        }),
                    _ => Ok(None),
                })
                .collect::<Checked<_>>()?
        } else {
            Vec::new()
        };
        let has_links = props.iter().chain(&rules).any(|Property(name, ..)| {
            name == "anchor"
                || focus_link(name)
                || SemanticProperty::RELATIONS
                    .iter()
                    .any(|field| name == field.name())
        });
        self.has_links |= has_links;
        Ok(Desired {
            node: MountedNode {
                identity,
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
                button_container: node.tag == "button" && !node.children.is_empty(),
                host_container: node.tag == "host_slot" || spec.is_some(),
            },
            seeds,
            children: self.children(scope, &node.children, depth + 1)?,
            positional: scope.positional && node.text("id").is_none(),
            link_scope: scope.link_scope,
            explicit_id: node.text("id").is_some_and(|id| !id.is_empty()),
            has_links,
        })
    }
    accessors! {
        fn check_edge_bindings<'a>(&mut self, props: impl IntoIterator<Item = &'a Property>) -> Checked<()> = {
            let mut cost: FxHashMap<&str, (usize, usize)> = FxHashMap::default();
            for Property(name, value, _, span) in props {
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
        fn property(&mut self, scope: &Scope<'_>, name: &str, entry: &Entry, spec: TagSpec, fallback: Option<&str>) -> Checked<PropertyValue> = {
            validate_authored_name(name, entry.span)?;
            if let Asset(reference) = &entry.value {
                let uri = self.program.source.asset_uri(entry.span, reference)?;
                if matches!(name, "texture" | "material") {
                    self.program.check_limit(SandboxLimit::ExprOps, 1, entry.span)?;
                    self.count_binding(entry.span)?;
                    let path = self.program.intern(self.store, None, &format_smolstr!("$asset::{uri}"), PathOrigin::Asset, entry.span)?;
                    return Ok(PropertyValue::Bound(BindingExpr::Direct(path)));
                }
                return Ok(PropertyValue::Literal(UiValue::Str(uri.as_str().into())));
            }
            let constant = self.program.expression(entry).and_then(Expr::constant).cloned().or_else(|| entry.literal());
            let value = if let Some(value) = constant {
                value
            } else {
                let mut expr = self.bind(scope, entry)?;
                expr.set_fallback(fallback);
                if expr.dependencies().next().is_some() {
                    if let Some(kind) = spec.and_then(|spec| spec.kind(name)).or_else(|| PropSchema::lookup("", name).kind.value_kind()) {
                        expr = expr.coerce(kind);
                    }
                    return Ok(PropertyValue::Bound(expr.into()));
                }
                self.evaluate(&expr, entry.span)?
            };
            let value = match spec.and_then(|spec| spec.kind(name)) {
                Some(kind) => coerce_kind(value, kind),
                None => {
                    let kind = PropSchema::lookup("", name).kind;
                    if let PropType::Enum(values) = kind
                        && let Some(value) = value.as_str() && !values.contains(&value)
                    {
                        return Err(invalid(entry.span, format!("invalid `{name}` value `{value}`")).into());
                    }
                    let value = if let Some(kind) = kind.value_kind().filter(|_| value.as_str().is_some()) { coerce_kind(value, kind) }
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
            visits: 0,
            bindings: 0,
            link_scope: 0,
            has_links: false,
        }
    }
}

fn is_rest_marker(entry: &Entry) -> bool {
    entry.name.is_none() && entry.as_str() == Some("...rest")
}

fn forwards_rest(node: &Node) -> bool {
    node.entries.iter().any(is_rest_marker)
        || matches!(node.tag.as_str(), "if" | "else-if" | "else")
            && node.children.iter().any(forwards_rest)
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
